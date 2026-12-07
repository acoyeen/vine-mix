//! The audio engine (`Engine` in `engine.cpp`).
//!
//! Threads:
//! * control threads (pipe server) call [`Engine::configure`],
//!   [`Engine::snapshot`], [`Engine::retry`] and [`Engine::recover`] under the
//!   configuration mutex;
//! * the mixer thread processes one 5 ms quantum per timer tick with Pro
//!   Audio MMCSS priority;
//! * the maintenance thread refreshes devices and applications once a second.
//!
//! Runtime ownership is entirely on control/maintenance threads. The mixer
//! only reads published runtimes through raw pointers and acknowledges a
//! generation after its final use of older runtimes (including the 10 ms
//! routing crossfade); only then are they retired and dropped. Device
//! workers therefore never stop or join on the mixer thread.

use std::cell::UnsafeCell;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;

use serde_json::Value;
use vinemix_ipc::{part, snapshot as field};
use vinemix_dsp::{live_spectrum, GraphProcessor, SpectrumConsumer, SpectrumProducer};
use vinemix_model::config::{Configuration, DeviceBinding, GraphNode};
use vinemix_model::identity;
use vinemix_model::json::ObjectBuilder;
use vinemix_model::limits::MAXIMUM_GRAPH_NODES;
use vinemix_model::plan::{compile_graph, graph_signal_channels, same_graph_topology, same_indexing, GraphPlan};
use vinemix_model::status::{ApplicationInfo, Endpoint, EngineStatus, NodeStatus, PathState};
use vinemix_model::validate::validate_and_compile;
use vinemix_model::GraphKind;
use vinemix_rt::{frame_queue, CaptureBufferReader, Consumer, Frame, MixClock, Producer, QUANTUM_FRAMES, SAMPLE_RATE};
use vinemix_wasapi::policy::LISTENING_DIRECT;
use vinemix_wasapi::{enumerate_audio_applications, process_capture_available, AudioWorker, DeviceCatalog, ProcessCaptureWorker, QueueEnd};

use crate::store::{ConfigurationStore, PendingSave, StoreError};

/// Bound on pending Echo histories (each ~6 MB) awaiting adoption.
const MAXIMUM_PENDING_ECHO_HISTORY_BYTES: usize = 256 * 1024 * 1024;
const MAXIMUM_RUNTIMES: usize = 128;
const QUEUE_FRAMES: usize = 9600;

/// State only the mixer thread touches after publication.
struct AudioCell<T>(UnsafeCell<T>);

// SAFETY: every `AudioCell` is mutated only by the single mixer thread (or
// before publication on the preparing thread, which hands it over through the
// release/acquire publication of the runtime pointer).
unsafe impl<T: Send> Sync for AudioCell<T> {}

impl<T> AudioCell<T> {
    fn new(value: T) -> Self {
        Self(UnsafeCell::new(value))
    }

    /// # Safety
    /// Only the mixer thread may call this after publication, and it must not
    /// hold two references to the same cell at once.
    #[allow(clippy::mut_from_ref)]
    unsafe fn get(&self) -> &mut T {
        // SAFETY: guaranteed by the caller.
        unsafe { &mut *self.0.get() }
    }

    /// Shared access for concurrent-safe readers (the processor's outputs
    /// are only read by the mixer itself).
    fn as_ptr(&self) -> *mut T {
        self.0.get()
    }
}

/// Errors returned to control clients.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EngineError {
    /// `revision_conflict`
    Conflict,
    /// `settings_write_failed`
    SettingsWrite(String),
    Message(String),
}

impl std::fmt::Display for EngineError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Conflict => f.write_str("Configuration revision conflict. Refresh and retry your change."),
            Self::SettingsWrite(message) | Self::Message(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for EngineError {}

impl From<StoreError> for EngineError {
    fn from(error: StoreError) -> Self {
        if error.write { Self::SettingsWrite(error.message) } else { Self::Message(error.message) }
    }
}

impl From<vinemix_model::ModelError> for EngineError {
    fn from(error: vinemix_model::ModelError) -> Self {
        Self::Message(error.message)
    }
}

fn message(text: &str) -> EngineError {
    EngineError::Message(text.into())
}

/// Where a logical output renders.
#[derive(Clone, Debug, PartialEq)]
struct OutputTarget {
    endpoint_id: String,
    transport: String,
    unavailable: PathState,
}

/// The endpoints that Listening outputs with Direct on resolve to. Output
/// nodes sharing a device share one stream, so Direct on any of them makes
/// the device direct for all of them.
fn direct_endpoints(nodes: &[GraphNode], devices: &[Endpoint]) -> Vec<String> {
    let mut direct: Vec<String> = Vec::new();
    for node in nodes.iter().filter(|n| n.kind == "output" && n.direct) {
        if let identity::Resolution::Active(endpoint, _) = identity::resolve(devices, &node.device, "render") {
            if !direct.contains(&endpoint.id) {
                direct.push(endpoint.id.clone());
            }
        }
    }
    direct
}

fn resolve_output(node: &GraphNode, devices: &[Endpoint], direct: &[String]) -> OutputTarget {
    let assigned = node.device.assigned();
    let listening = if node.direct { LISTENING_DIRECT } else { "listening" };
    let mut result = OutputTarget {
        endpoint_id: String::new(),
        transport: if node.kind == "virtualOutput" { "vacLite".into() } else { listening.into() },
        unavailable: PathState::with(
            if assigned { "Waiting" } else { "Unassigned" },
            if assigned { "Waiting for device" } else { "" },
            if assigned { "device_unavailable" } else { "" },
        ),
    };
    // The same identity rule as input workers, validation and the chooser.
    let exact = identity::exact(devices, &node.device, "render");
    let matched = match identity::resolve(devices, &node.device, "render") {
        identity::Resolution::Active(endpoint, _) => Some(endpoint),
        identity::Resolution::Ambiguous => {
            // An ambiguous fallback stays unresolved.
            result.unavailable.message = "Several devices match the saved output; select the device again".into();
            return result;
        }
        identity::Resolution::Unresolved => None,
    };
    let Some(matched) = matched else {
        if let Some(exact) = exact {
            result.unavailable.endpoint_id.clone_from(&exact.id);
            result.unavailable.rate = exact.rate;
            result.unavailable.channels = exact.channels;
            if exact.state == "Disabled" {
                result.unavailable.reason = "device_disabled".into();
                result.unavailable.message = "Device disabled in Windows Sound settings".into();
            }
        }
        return result;
    };
    if (node.kind == "output" && !matched.is_listening()) || (node.kind == "virtualOutput" && matched.transport != "vacLite") {
        result.unavailable.message = if node.kind == "output" {
            "Choose a listening device here; use Virtual output for VAC".into()
        } else {
            "Choose the VAC Lite send endpoint for a virtual microphone output".into()
        };
        result.unavailable.state = "Error".into();
        result.unavailable.reason.clear();
        return result;
    }
    result.endpoint_id.clone_from(&matched.id);
    if node.kind == "output" && direct.contains(&matched.id) {
        result.transport = LISTENING_DIRECT.into();
    }
    result
}

/// A device or application stream shared by every runtime that uses it.
struct Port {
    identity: GraphNode,
    output: Option<OutputTarget>,
    device: Option<AudioWorker>,
    app: Option<ProcessCaptureWorker>,
    /// Sources: the mixer's consumer and startup reader.
    consumer: Option<AudioCell<Consumer>>,
    reader: AudioCell<CaptureBufferReader>,
    /// Sinks: the mixer's producer.
    producer: Option<AudioCell<Producer>>,
    activated: Mutex<bool>,
}

impl Port {
    fn new(node: &GraphNode, kind: GraphKind, catalog: &Arc<DeviceCatalog>, output: Option<OutputTarget>) -> Result<Self, EngineError> {
        let (producer, consumer, monitor) = frame_queue(QUEUE_FRAMES);
        let failed = |_| message("Cannot start an audio device worker.");
        let (device, app, consumer, producer) = if kind == GraphKind::AppInput {
            let worker = ProcessCaptureWorker::new(producer, monitor.clone()).map_err(failed)?;
            (None, Some(worker), Some(AudioCell::new(consumer)), None)
        } else if kind.is_source() {
            let transport = if kind == GraphKind::VirtualInput { "vbCable" } else { "" };
            let worker = AudioWorker::new(
                kind == GraphKind::Microphone,
                QueueEnd::Capture(producer),
                monitor.clone(),
                catalog.clone(),
                transport,
            )
            .map_err(failed)?;
            (Some(worker), None, Some(AudioCell::new(consumer)), None)
        } else {
            // The resolved target decides shared or exclusive playback.
            let fallback = if kind == GraphKind::VirtualOutput { "vacLite" } else { "listening" };
            let transport = output.as_ref().map_or(fallback, |target| target.transport.as_str());
            let worker =
                AudioWorker::new(false, QueueEnd::Render(consumer), monitor.clone(), catalog.clone(), transport).map_err(failed)?;
            (Some(worker), None, None, Some(AudioCell::new(producer)))
        };
        Ok(Self {
            identity: node.clone(),
            output,
            device,
            app,
            consumer,
            reader: AudioCell::new(CaptureBufferReader::default()),
            producer,
            activated: Mutex::new(false),
        })
    }

    fn matches(&self, node: &GraphNode, target: Option<&OutputTarget>) -> bool {
        if self.output.is_some() || target.is_some() {
            let (Some(output), Some(target)) = (&self.output, target) else { return false };
            if output.transport != target.transport {
                return false;
            }
            if !output.endpoint_id.is_empty() || !target.endpoint_id.is_empty() {
                return output.endpoint_id == target.endpoint_id;
            }
            // Unresolved bindings cannot open a device until every logical
            // destination is reconciled against the same catalog.
            return self.identity.kind == node.kind
                && self.identity.device.id == node.device.id
                && self.identity.device.stable_id == node.device.stable_id
                && output.unavailable.message == target.unavailable.message
                && output.unavailable.endpoint_id == target.unavailable.endpoint_id
                && output.unavailable.channels == target.unavailable.channels
                && output.unavailable.rate == target.unavailable.rate;
        }
        self.identity.kind == node.kind
            && self.identity.device.same_device(&node.device)
            && self.identity.app.same_process(&node.app)
    }

    fn activate(&self) {
        let mut activated = self.activated.lock().unwrap_or_else(|e| e.into_inner());
        if *activated {
            return;
        }
        if let Some(device) = &self.device {
            // An output worker owns exactly one resolved endpoint; stable-ID
            // fallback is coordinated centrally, never raced by workers.
            let selection = match &self.output {
                Some(output) => DeviceBinding {
                    id: output.endpoint_id.clone(),
                    stable_id: String::new(),
                    name: self.identity.device.name.clone(),
                    channel: -1,
                },
                None => self.identity.device.clone(),
            };
            device.configure(selection);
        }
        if let Some(app) = &self.app {
            app.configure(self.identity.app.clone());
        }
        *activated = true;
    }

    fn ready(&self) -> bool {
        match (&self.device, &self.app) {
            (Some(device), _) => device.ready(),
            (_, Some(app)) => app.ready(),
            _ => false,
        }
    }

    fn status(&self) -> PathState {
        if let Some(output) = &self.output {
            if output.endpoint_id.is_empty() {
                return output.unavailable.clone();
            }
        }
        match (&self.device, &self.app) {
            (Some(device), _) => device.status(),
            (_, Some(app)) => app.status(),
            _ => PathState::default(),
        }
    }

    fn retry(&self) {
        if let Some(device) = &self.device {
            device.retry();
        } else if let Some(app) = &self.app {
            app.retry();
        }
    }
}

/// Audio frames in one meter hold window (50 ms). A reader sees the largest
/// value of the last one to two windows, so polling at least that often
/// misses no peak.
const HOLD_FRAMES: u64 = SAMPLE_RATE as u64 / 20;

fn hold_window(audio_frames: u64) -> u32 {
    (audio_frames / HOLD_FRAMES) as u32
}

/// A meter value the mixer raises and any number of clients read. Reading
/// changes nothing, so one client cannot take a peak from another; a value
/// simply ages out. Each slot holds the maximum of one window, tagged with
/// that window so that a slot the mixer has stopped writing reads as empty.
#[derive(Debug)]
struct Held {
    slots: [AtomicU64; 2],
    floor: f32,
}

impl Held {
    fn new(floor: f32) -> Self {
        let empty = || AtomicU64::new(Self::pack(0, floor));
        Self { slots: [empty(), empty()], floor }
    }

    fn pack(window: u32, value: f32) -> u64 {
        u64::from(window) << 32 | u64::from(value.to_bits())
    }

    fn unpack(slot: u64) -> (u32, f32) {
        ((slot >> 32) as u32, f32::from_bits(slot as u32))
    }

    /// Mixer thread only.
    fn raise(&self, window: u32, value: f32) {
        let slot = &self.slots[(window & 1) as usize];
        let (held_window, held) = Self::unpack(slot.load(Ordering::Relaxed));
        if held_window != window || held < value {
            slot.store(Self::pack(window, value), Ordering::Relaxed);
        }
    }

    /// Mixer thread only.
    fn clear(&self) {
        for slot in &self.slots {
            slot.store(Self::pack(0, self.floor), Ordering::Relaxed);
        }
    }

    fn read(&self, window: u32) -> f32 {
        self.slots.iter().fold(self.floor, |highest, slot| {
            let (held_window, held) = Self::unpack(slot.load(Ordering::Relaxed));
            // The mixer may already be one window ahead of the reader.
            let age = window.wrapping_sub(held_window) as i32;
            if age <= 1 { highest.max(held) } else { highest }
        })
    }
}

/// Lock-free per-node meters, held across runtimes by node id.
#[derive(Debug)]
struct Meter {
    peak_left: Held,
    peak_right: Held,
    gain_reduction_db: Held,
    detector_db: Held,
    dynamics_frame: AtomicU64,
    /// 1.0 while a clip is held.
    clipped: Held,
}

impl Default for Meter {
    fn default() -> Self {
        Self {
            peak_left: Held::new(0.0),
            peak_right: Held::new(0.0),
            gain_reduction_db: Held::new(0.0),
            detector_db: Held::new(-96.0),
            dynamics_frame: AtomicU64::new(0),
            clipped: Held::new(0.0),
        }
    }
}

/// An EQ node's analyser: the mixer feeds the producer, snapshots read.
struct Spectrum {
    producer: AudioCell<SpectrumProducer>,
    consumer: Mutex<SpectrumConsumer>,
}

impl Spectrum {
    fn new(revision: u64) -> Self {
        let (producer, consumer) = live_spectrum(revision);
        Self { producer: AudioCell::new(producer), consumer: Mutex::new(consumer) }
    }
}

/// One published graph with its streams, meters and analysers.
struct Runtime {
    generation: u64,
    plan: GraphPlan,
    /// Shared by consecutive runtimes that differ only in parameters: the
    /// mixer then retargets it in place instead of adopting a new one.
    processor: Arc<AudioCell<GraphProcessor>>,
    ports: Vec<Option<Arc<Port>>>,
    meters: Vec<Arc<Meter>>,
    spectra: Vec<Option<Arc<Spectrum>>>,
}

struct ConfigState {
    store: ConfigurationStore,
    configuration: Configuration,
    /// Advances whenever `configuration` is replaced (snapshot gating).
    configuration_generation: u64,
    // Boxed on purpose: the mixer holds raw pointers to published runtimes,
    // so a runtime must keep its address when this list grows or shrinks.
    #[allow(clippy::vec_box)]
    runtimes: Vec<Box<Runtime>>,
    next_generation: u64,
    warning: String,
    /// `configuration` holds changes applied with `persist: false` that the
    /// settings file does not have yet.
    unsaved: bool,
}

/// The device and application lists carried by snapshots.
#[derive(Debug, Default)]
struct Inventory {
    endpoints: Vec<Endpoint>,
    applications: Vec<ApplicationInfo>,
    /// Advances whenever either list changes (snapshot gating).
    generation: u64,
}

/// What a control client says it already holds, as the opaque tokens of an
/// earlier snapshot. A part whose token is still current is left out of the
/// reply: polling at 30 Hz then carries telemetry, not an unchanged
/// configuration and device list. Absent (older clients), everything is sent.
#[derive(Clone, Copy, Debug, Default)]
pub struct Known<'a> {
    pub configuration: Option<&'a str>,
    pub inventory: Option<&'a str>,
}

/// What a control client is currently showing. Work that only feeds a
/// display is done on demand: an EQ's spectrum is analysed only while some
/// client lists that node, and running applications are enumerated only
/// while a client wants the list. A client that says nothing (older
/// clients) is treated as wanting everything, as before.
#[derive(Clone, Copy, Debug, Default)]
pub struct Interest<'a> {
    /// EQ node ids whose spectrum is on screen; `None` means all.
    pub spectrum: Option<&'a [&'a str]>,
    /// Whether the application list is wanted; `None` means yes.
    pub applications: Option<bool>,
}

/// How long one request's interest in the application list lasts. The
/// desktop polls at least once a second while it wants the list.
const APPLICATION_INTEREST: std::time::Duration = std::time::Duration::from_secs(3);

struct Inner {
    state: Mutex<ConfigState>,
    published: AtomicPtr<Runtime>,
    active_generation: AtomicU64,
    stopping: AtomicBool,
    resume_requested: AtomicBool,
    audio_frames: AtomicU64,
    processing_load: crate::processing_load::ProcessingLoadPublication,
    spectrum_revision: AtomicU64,
    stop_event: vinemix_wasapi::win::Event,
    catalog: Arc<DeviceCatalog>,
    inventory: Mutex<Inventory>,
    /// Distinguishes this engine's snapshot tokens from any other engine's.
    token_seed: u64,
    /// When the engine was created; the clock for `applications_wanted_until`.
    created: std::time::Instant,
    /// Milliseconds after `created` until which a client wants the
    /// application list (0: nobody has asked).
    applications_wanted_until: AtomicU64,
    /// Wakes maintenance when interest in the application list resumes.
    maintenance_wake: vinemix_wasapi::win::Event,
    /// Set by the mixer when it moves to a newer runtime: maintenance then
    /// retires the older ones without waiting for its next pass.
    retire_wake: vinemix_wasapi::win::Event,
    /// The settings file's physical location, refreshed by maintenance so
    /// that snapshots never open the file while holding the state lock.
    physical_settings: Mutex<Option<String>>,
    /// Held by whatever replaces the configuration or writes the settings
    /// file, so that the file can be written with the state lock released.
    /// Taken before `state`, never while holding it.
    commit: Mutex<()>,
    /// Runtimes that are no longer used. Dropping one stops its streams,
    /// which joins their threads and can block in a driver, so maintenance
    /// drops them with no lock held (see `discard` and `dispose`).
    retired: Mutex<Vec<Box<dyn Send>>>,
    log: crate::log::Log,
    started: AtomicBool,
}

/// The engine. Dropping it stops audio and joins every thread.
pub struct Engine {
    inner: Arc<Inner>,
    threads: Mutex<Vec<JoinHandle<()>>>,
}

impl std::fmt::Debug for Engine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Engine").finish_non_exhaustive()
    }
}

fn lock(inner: &Inner) -> MutexGuard<'_, ConfigState> {
    inner.state.lock().unwrap_or_else(|e| e.into_inner())
}

fn commit(inner: &Inner) -> MutexGuard<'_, ()> {
    inner.commit.lock().unwrap_or_else(|e| e.into_inner())
}

/// Hands something whose drop may block to maintenance.
fn discard(inner: &Inner, item: Box<dyn Send>) {
    inner.retired.lock().unwrap_or_else(|e| e.into_inner()).push(item);
    inner.retire_wake.set();
}

/// Drops what [`discard`] queued. The caller holds no lock: a stream that
/// hangs while stopping then delays only this thread.
fn dispose(inner: &Inner) {
    let retired = std::mem::take(&mut *inner.retired.lock().unwrap_or_else(|e| e.into_inner()));
    drop(retired);
}

fn qpc() -> i64 {
    let mut value = 0i64;
    // SAFETY: valid output pointer.
    unsafe {
        let _ = windows::Win32::System::Performance::QueryPerformanceCounter(&mut value);
    }
    value
}

fn qpc_frequency() -> i64 {
    let mut value = 0i64;
    // SAFETY: valid output pointer.
    unsafe {
        let _ = windows::Win32::System::Performance::QueryPerformanceFrequency(&mut value);
    }
    value.max(1)
}

impl Engine {
    /// Loads settings and starts the device catalog. Audio starts with [`Engine::start`].
    pub fn new(settings: Option<PathBuf>) -> Result<Self, EngineError> {
        let mut store = ConfigurationStore::new(settings)?;
        let configuration = store.load();
        let warning = store.warning().to_owned();
        let log_path = store.path().parent().map(|p| p.join("engine.log")).unwrap_or_else(|| PathBuf::from("engine.log"));
        let catalog = Arc::new(DeviceCatalog::new().map_err(|_| message("Could not create device notification events"))?);
        let endpoints = catalog.enumerate();
        let physical_settings = physical_settings_path(&store);
        let inner = Arc::new(Inner {
            state: Mutex::new(ConfigState { store, configuration, configuration_generation: 1, runtimes: Vec::new(), next_generation: 0, warning, unsaved: false }),
            published: AtomicPtr::new(std::ptr::null_mut()),
            active_generation: AtomicU64::new(0),
            stopping: AtomicBool::new(false),
            resume_requested: AtomicBool::new(false),
            audio_frames: AtomicU64::new(0),
            processing_load: crate::processing_load::ProcessingLoadPublication::default(),
            // Seed visual continuity identities from the monotonic counter so a
            // reconnected UI never mistakes a new engine's spectrum for an old one.
            spectrum_revision: AtomicU64::new(qpc() as u64),
            stop_event: vinemix_wasapi::win::Event::new(true).map_err(|_| message("Cannot create the audio engine stop event."))?,
            catalog,
            inventory: Mutex::new(Inventory { endpoints, applications: Vec::new(), generation: 1 }),
            token_seed: (qpc() as u64) ^ (u64::from(std::process::id()) << 32),
            created: std::time::Instant::now(),
            applications_wanted_until: AtomicU64::new(0),
            maintenance_wake: vinemix_wasapi::win::Event::new(false).map_err(|_| message("Cannot create the maintenance event."))?,
            retire_wake: vinemix_wasapi::win::Event::new(false).map_err(|_| message("Cannot create the maintenance event."))?,
            physical_settings: Mutex::new(physical_settings),
            commit: Mutex::new(()),
            retired: Mutex::new(Vec::new()),
            log: crate::log::Log::new(log_path),
            started: AtomicBool::new(false),
        });
        Ok(Self { inner, threads: Mutex::new(Vec::new()) })
    }

    pub fn start(&self) -> Result<(), EngineError> {
        let inner = &self.inner;
        // Hold the lifecycle mutex through publication, thread creation and
        // any rollback. A concurrent stop must join this mixer before reclaiming.
        let mut threads = self.threads.lock().unwrap_or_else(|e| e.into_inner());
        if inner.started.swap(true, Ordering::AcqRel) {
            return Ok(());
        }
        // A new session, including a same-object restart.
        inner.processing_load.publish(&vinemix_model::status::ProcessingLoadStatus::default());
        inner.stopping.store(false, Ordering::Release);
        inner.stop_event.reset();
        let result = (|| -> Result<(), EngineError> {
            {
                let _commit = commit(inner);
                let mut state = lock(inner);
                if state.store.writable() {
                    let plan = compile_graph(&state.configuration.graph)?;
                    let configuration = state.configuration.clone();
                    let runtime = prepare(inner, &mut state, &configuration, plan, None, &inner.catalog.enumerate())?;
                    publish(inner, &mut state, runtime);
                }
            }
            let mixer = inner.clone();
            let maintenance = inner.clone();
            threads.push(
                std::thread::Builder::new()
                    .name("vinemix-mixer".into())
                    .spawn(move || mix_loop(&mixer))
                    .map_err(|_| message("Cannot start the mixer thread."))?,
            );
            threads.push(
                std::thread::Builder::new()
                    .name("vinemix-maintenance".into())
                    .spawn(move || maintenance_loop(&maintenance))
                    .map_err(|_| message("Cannot start the maintenance thread."))?,
            );
            inner.log.write("Canvas engine started. Device assignments are explicit; Windows defaults are unchanged.");
            Ok(())
        })();
        if result.is_err() {
            // A half-started engine must not stay alive.
            self.stop_locked(&mut threads);
        }
        result
    }

    pub fn request_stop(&self) {
        request_stop(&self.inner);
    }

    pub fn stopping(&self) -> bool {
        self.inner.stopping.load(Ordering::Acquire)
    }

    /// Stops audio, joins threads and stops every device worker.
    pub fn stop(&self) {
        let mut threads = self.threads.lock().unwrap_or_else(|e| e.into_inner());
        self.stop_locked(&mut threads);
    }

    fn stop_locked(&self, threads: &mut Vec<JoinHandle<()>>) {
        request_stop(&self.inner);
        for thread in threads.drain(..) {
            let _ = thread.join();
        }
        self.flush_logged();
        let runtimes = {
            let mut state = lock(&self.inner);
            self.inner.published.store(std::ptr::null_mut(), Ordering::Release);
            self.inner.started.store(false, Ordering::Release);
            std::mem::take(&mut state.runtimes)
        };
        // Shared ports stop and join here, never on the mixer thread and
        // never under the state lock.
        drop(runtimes);
        dispose(&self.inner);
    }

    /// Called once by the engine executable. Embedded and test engines leave
    /// the host process's panic reporting alone.
    pub fn install_panic_reporter(&self) {
        let panic_log = crate::log::Log::new(self.inner.log.path().to_owned());
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            panic_log.write(&format!("Fatal error: {info}"));
            previous(info);
        }));
    }

    pub fn endpoints(&self) -> Vec<Endpoint> {
        self.inner.inventory.lock().unwrap_or_else(|e| e.into_inner()).endpoints.clone()
    }

    /// Applies a full configuration if `expected_revision` is current.
    ///
    /// With `persist` false the configuration takes effect but the settings
    /// file is left alone: a control being dragged sends many of these and
    /// one persisting configure when the drag ends. Whatever is still
    /// unwritten is written by [`flush`](Self::flush), which runs when the
    /// client disconnects and when the engine stops.
    pub fn configure(&self, config: Configuration, expected_revision: u64, persist: bool) -> Result<(), EngineError> {
        self.configure_with(config, expected_revision, persist, PendingSave::write)
    }

    /// [`configure`](Self::configure) with the settings write supplied by
    /// the caller. `write` runs with the state lock released: snapshots and
    /// maintenance carry on while slow storage is syncing.
    fn configure_with(
        &self,
        mut config: Configuration,
        expected_revision: u64,
        persist: bool,
        write: impl FnOnce(&PendingSave) -> Result<(), StoreError>,
    ) -> Result<(), EngineError> {
        let inner = &*self.inner;
        let _commit = commit(inner);
        verify_workspace_location(inner)?;
        let mut state = lock(inner);
        if !state.store.writable() {
            return Err(message("Choose workspace recovery before changing the configuration."));
        }
        if expected_revision != state.configuration.revision {
            return Err(EngineError::Conflict);
        }
        if state.configuration.revision == u64::MAX {
            return Err(message("The configuration revision cannot be advanced."));
        }
        retire(inner, &mut state);
        if state.runtimes.len() >= MAXIMUM_RUNTIMES {
            return Err(message("The audio engine is not adopting changes. Wait briefly or restart the engine."));
        }
        config.revision = state.configuration.revision + 1;
        // One validation and one compilation per accepted edit: the plan
        // built here is the one published, and the store accepts the proof.
        let (validated, plan) = validate_and_compile(&config)?;
        let devices = inner.catalog.enumerate();
        validate_endpoints(&devices, &config)?;
        let current = inner.published.load(Ordering::Acquire);
        // SAFETY: published runtimes are owned by `state.runtimes`, which we hold.
        let current = unsafe { current.as_ref() };
        let same_plan = current.is_some_and(|c| c.plan == plan);
        let direct = direct_endpoints(&config.graph.nodes, &devices);
        // Every stream the published runtime uses is still the right one.
        let ports_unchanged = current.is_some_and(|c| {
            (same_plan || same_indexing(&c.plan, &plan)) && {
                plan.nodes.iter().enumerate().all(|(i, node)| {
                    let target = node.kind.is_sink().then(|| resolve_output(&config.graph.nodes[i], &devices, &direct));
                    c.ports[i].as_ref().is_none_or(|port| port.matches(&config.graph.nodes[i], target.as_ref()))
                })
            }
        });
        let audio_unchanged = same_plan && ports_unchanged;
        // A parameter edit (same nodes, cables and streams) keeps the
        // processor: no effect storage is allocated and no state is copied.
        let share = if ports_unchanged { current.map(|c| c.processor.clone()) } else { None };
        // Checked and serialised here, written below with the lock released.
        let pending = if persist { Some(state.store.prepare_save(validated)?) } else { None };
        let runtime = if audio_unchanged { None } else { Some(prepare(inner, &mut state, &config, plan, share, &devices)?) };
        drop(state);
        if let Some(pending) = &pending
            && let Err(error) = write(pending)
        {
            if let Some(runtime) = runtime {
                discard(inner, runtime);
            }
            return Err(error.into());
        }
        // `commit` is still held: nothing else has replaced the configuration,
        // published a runtime or touched the store since the checks above.
        let mut state = lock(inner);
        if pending.is_some() {
            state.store.finish_save();
            state.unsaved = false;
        } else {
            state.unsaved = true;
        }
        state.configuration = config;
        state.configuration_generation += 1;
        // Canvas positions, names and reset anchors persist, but they never
        // rebuild denoiser plans or reverb delays at the next audio boundary.
        if let Some(runtime) = runtime {
            publish(inner, &mut state, runtime);
        }
        Ok(())
    }

    /// Writes a configuration that was applied with `persist: false`.
    pub fn flush(&self) -> Result<(), EngineError> {
        let inner = &*self.inner;
        let _commit = commit(inner);
        let configuration = {
            let mut state = lock(inner);
            if !state.unsaved {
                return Ok(());
            }
            if !state.store.writable() {
                state.unsaved = false;
                return Ok(());
            }
            state.configuration.clone()
        };
        verify_workspace_location(inner)?;
        let (validated, _) = validate_and_compile(&configuration)?;
        let pending = lock(inner).store.prepare_save(validated)?;
        pending.write()?;
        let mut state = lock(inner);
        state.store.finish_save();
        state.unsaved = false;
        Ok(())
    }

    /// [`flush`](Self::flush) where nobody is left to tell: the failure is
    /// recorded in the engine log.
    pub fn flush_logged(&self) {
        if let Err(error) = self.flush() {
            self.inner.log.write(&format!("The latest adjustment could not be saved: {error}"));
        }
    }

    /// Re-enumerates devices and reopens every stream.
    pub fn retry(&self) {
        reopen(&self.inner, Reopen::All);
    }

    pub fn recover(&self, action: &str) -> Result<(), EngineError> {
        let inner = &*self.inner;
        let _commit = commit(inner);
        verify_workspace_location(inner)?;
        let mut state = lock(inner);
        let recovered = state.store.recover(action)?;
        state.configuration = recovered;
        state.unsaved = false;
        state.configuration_generation += 1;
        *inner.physical_settings.lock().unwrap_or_else(|e| e.into_inner()) = physical_settings_path(&state.store);
        state.warning = state.store.warning().to_owned();
        if !state.store.writable() || !inner.started.load(Ordering::Acquire) {
            return Ok(());
        }
        let configuration = state.configuration.clone();
        let result = compile_graph(&configuration.graph)
            .map_err(EngineError::from)
            .and_then(|plan| prepare(inner, &mut state, &configuration, plan, None, &inner.catalog.enumerate()));
        match result {
            Ok(runtime) => {
                publish(inner, &mut state, runtime);
                Ok(())
            }
            Err(error) => {
                state.store.pause_for_recovery(
                    "The workspace was recovered, but audio could not start. Audio and saving remain paused. Retry to reconnect safely.",
                );
                state.warning = state.store.warning().to_owned();
                Err(error)
            }
        }
    }

    /// The full engine snapshot (protocol v1 `snapshot` object).
    pub fn snapshot(&self) -> Value {
        snapshot(&self.inner, Known::default(), Interest::default())
    }

    /// The snapshot without the parts `known` shows the client already has,
    /// doing display-only work for what `interest` says is being shown.
    pub fn snapshot_for(&self, known: Known<'_>, interest: Interest<'_>) -> Value {
        snapshot(&self.inner, known, interest)
    }

    /// Whether maintenance is currently enumerating applications (a client
    /// asked for the list within the interest window).
    pub fn applications_wanted(&self) -> bool {
        applications_wanted(&self.inner)
    }

    /// The configuration revision, without building a snapshot.
    pub fn revision(&self) -> u64 {
        lock(&self.inner).configuration.revision
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.stop();
    }
}

fn request_stop(inner: &Inner) {
    inner.stopping.store(true, Ordering::Release);
    inner.stop_event.set();
}

/// Which streams a re-enumeration reopens.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Reopen {
    /// An explicit retry.
    All,
    /// After the machine woke: a stream that is running, or on its way
    /// there, is not interrupted a second time.
    Faulted,
}

/// A stream that stopped on an error or is waiting for its device.
fn shows_fault(state: &str) -> bool {
    matches!(state, "Error" | "Waiting")
}

fn reopen(inner: &Inner, which: Reopen) {
    inner.catalog.refresh();
    let state = lock(inner);
    let mut visited: HashSet<*const Port> = HashSet::new();
    for runtime in &state.runtimes {
        for port in runtime.ports.iter().flatten() {
            if visited.insert(Arc::as_ptr(port)) && (which == Reopen::All || shows_fault(&port.status().state)) {
                port.retry();
            }
        }
    }
}

/// Endpoint checks shared with the desktop's device pickers.
pub fn validate_endpoints(devices: &[Endpoint], config: &Configuration) -> Result<(), EngineError> {
    for node in &config.graph.nodes {
        if !node.device.assigned() {
            continue;
        }
        let capture = node.kind == "microphone" || node.kind == "virtualInput";
        let render = node.kind == "output" || node.kind == "virtualOutput";
        if !capture && !render {
            continue;
        }
        let direction = if capture { "capture" } else { "render" };
        // Worker resolution: ambiguous identities stay saved, unresolved.
        let exact = identity::exact(devices, &node.device, direction);
        let matched = match identity::resolve(devices, &node.device, direction) {
            identity::Resolution::Active(endpoint, _) => Some(endpoint),
            identity::Resolution::Ambiguous => continue,
            identity::Resolution::Unresolved => None,
        };
        let matched = matched.or(exact);
        let Some(matched) = matched else {
            if !node.device.id.is_empty() && devices.iter().any(|e| e.id == node.device.id && e.direction != direction) {
                return Err(message("The device has the wrong audio direction for this node."));
            }
            continue;
        };
        if node.kind == "output" && !matched.is_listening() {
            return Err(message("Choose a listening device here; use Virtual output for VAC."));
        }
        if node.kind == "virtualInput" && matched.transport != "vbCable" {
            return Err(message("Choose the base VB-CABLE receive endpoint for a virtual input."));
        }
        if node.kind == "virtualOutput" && matched.transport != "vacLite" {
            return Err(message("Choose the VAC Lite send endpoint for a virtual microphone output."));
        }
        if node.kind == "microphone" && matched.channels != 0 && node.device.channel >= matched.channels as i32 {
            return Err(message("The selected microphone channel is not available."));
        }
    }
    Ok(())
}

/// Takes the runtimes the mixer has acknowledged it no longer uses out of
/// the state. Their streams are stopped by maintenance, not under the lock.
fn retire(inner: &Inner, state: &mut ConfigState) {
    let active = inner.active_generation.load(Ordering::Acquire);
    for runtime in state.runtimes.extract_if(.., |runtime| runtime.generation < active) {
        discard(inner, runtime);
    }
}

fn publish(inner: &Inner, state: &mut ConfigState, mut runtime: Box<Runtime>) {
    let pointer: *mut Runtime = &mut *runtime;
    state.runtimes.push(runtime);
    inner.published.store(pointer, Ordering::Release);
}

/// Builds a processor for `plan`, first bounding the long Echo buffers that
/// are waiting for adoption (the settled active runtime's are not pending,
/// and runtimes sharing one processor share one history).
fn new_processor(inner: &Inner, state: &ConfigState, plan: &GraphPlan) -> Result<Arc<AudioCell<GraphProcessor>>, EngineError> {
    let active = inner.active_generation.load(Ordering::Acquire);
    let settled: Vec<*const AudioCell<GraphProcessor>> =
        state.runtimes.iter().filter(|r| r.generation <= active).map(|r| Arc::as_ptr(&r.processor)).collect();
    let mut counted = settled.clone();
    let mut pending = GraphProcessor::echo_history_bytes(plan);
    for retained in &state.runtimes {
        let pointer = Arc::as_ptr(&retained.processor);
        if retained.generation > active && !counted.contains(&pointer) {
            counted.push(pointer);
            pending += GraphProcessor::echo_history_bytes(&retained.plan);
        }
    }
    if pending > MAXIMUM_PENDING_ECHO_HISTORY_BYTES {
        return Err(message("The audio engine is still applying Echo changes. Wait briefly and try again."));
    }
    let mut processor = GraphProcessor::new();
    processor.prepare(plan);
    Ok(Arc::new(AudioCell::new(processor)))
}

/// Prepares a runtime for `plan`. `share` is the published runtime's
/// processor when the caller found the edit to be parameters-only; it is used
/// only if every stream of the new runtime turns out to be the published
/// runtime's own stream object.
fn prepare(
    inner: &Inner,
    state: &mut ConfigState,
    config: &Configuration,
    plan: GraphPlan,
    share: Option<Arc<AudioCell<GraphProcessor>>>,
    devices: &[Endpoint],
) -> Result<Box<Runtime>, EngineError> {
    retire(inner, state);
    // Bound pending long Echo buffers before allocating, opening workers or
    // saving. A shared processor allocates nothing.
    let processor = match share.clone() {
        Some(processor) => processor,
        None => new_processor(inner, state, &plan)?,
    };
    state.next_generation += 1;
    let count = plan.nodes.len();
    let mut runtime = Box::new(Runtime {
        generation: state.next_generation,
        plan,
        processor,
        ports: (0..count).map(|_| None).collect(),
        meters: Vec::with_capacity(count),
        spectra: (0..count).map(|_| None).collect(),
    });
    let previous = inner.published.load(Ordering::Acquire);
    // SAFETY: the published runtime is owned by `state.runtimes`, held here.
    let previous = unsafe { previous.as_ref() };
    let direct = direct_endpoints(&config.graph.nodes, devices);
    for i in 0..count {
        let node = &config.graph.nodes[i];
        let kind = runtime.plan.nodes[i].kind;
        let mut meter = None;
        if let Some(previous) = previous {
            if let Some(j) = previous.plan.nodes.iter().position(|n| n.id == node.id) {
                meter = Some(previous.meters[j].clone());
                if kind == GraphKind::Eq && previous.plan.nodes[j].kind == GraphKind::Eq {
                    runtime.spectra[i].clone_from(&previous.spectra[j]);
                }
            }
        }
        runtime.meters.push(meter.unwrap_or_default());
        let target = kind.is_sink().then(|| resolve_output(node, devices, &direct));
        if kind == GraphKind::Eq && runtime.spectra[i].is_none() {
            let revision = inner.spectrum_revision.fetch_add(1, Ordering::Relaxed) + 1;
            runtime.spectra[i] = Some(Arc::new(Spectrum::new(revision)));
        }
        if kind.is_source() || kind.is_sink() {
            // Capture is read once and fanned out; outputs sharing an
            // endpoint are summed into one queue write.
            let shared = runtime.ports[..i].iter().flatten().find(|port| port.matches(node, target.as_ref())).cloned();
            // A rapid A -> B -> A assignment can revisit a still-live older
            // plan: reuse its worker instead of opening the hardware twice.
            let retained = shared.or_else(|| {
                state
                    .runtimes
                    .iter()
                    .rev()
                    .find_map(|r| r.ports.iter().flatten().find(|port| port.matches(node, target.as_ref())).cloned())
            });
            let port = match retained {
                Some(port) => port,
                None => match Port::new(node, kind, &inner.catalog, target) {
                    Ok(port) => Arc::new(port),
                    Err(error) => {
                        // The streams opened so far stop outside the lock.
                        discard(inner, runtime);
                        return Err(error);
                    }
                },
            };
            port.activate();
            runtime.ports[i] = Some(port);
        }
    }
    if share.is_some() {
        // The mixer retargets a shared processor without a crossfade, which
        // is only right when no stream changed. Normally guaranteed by the
        // caller's check; verified here against the actual stream objects.
        let unchanged = previous.is_some_and(|previous| {
            previous.ports.len() == runtime.ports.len() && runtime.ports.iter().zip(&previous.ports).all(|(a, b)| same_port(a, b))
        });
        if !unchanged {
            match new_processor(inner, state, &runtime.plan) {
                Ok(processor) => runtime.processor = processor,
                Err(error) => {
                    discard(inner, runtime);
                    return Err(error);
                }
            }
        }
    }
    Ok(runtime)
}

/// Device return or alias convergence: a runtime-only reconciliation that
/// keeps saved choices, revision, controls and history intact.
fn refresh_output_ports(inner: &Inner, state: &mut ConfigState, log: &mut Vec<String>) {
    let current = inner.published.load(Ordering::Acquire);
    // SAFETY: owned by `state.runtimes`, held here.
    let Some(current) = (unsafe { current.as_ref() }) else { return };
    if !state.store.writable() || state.runtimes.len() >= MAXIMUM_RUNTIMES {
        return;
    }
    let devices = inner.catalog.enumerate();
    let direct = direct_endpoints(&state.configuration.graph.nodes, &devices);
    let stale = current.plan.nodes.iter().enumerate().any(|(i, plan_node)| {
        if !plan_node.kind.is_sink() {
            return false;
        }
        let node = &state.configuration.graph.nodes[i];
        let target = resolve_output(node, &devices, &direct);
        !current.ports[i].as_ref().is_some_and(|port| port.matches(node, Some(&target)))
    });
    if stale {
        let configuration = state.configuration.clone();
        let result = compile_graph(&configuration.graph)
            .map_err(EngineError::from)
            .and_then(|plan| prepare(inner, state, &configuration, plan, None, &devices));
        match result {
            Ok(runtime) => publish(inner, state, runtime),
            Err(error) => log.push(format!("Output refresh: {error}")),
        }
    }
}

/// Opens the settings file, so the state lock is held only to read its path.
fn verify_workspace_location(inner: &Inner) -> Result<(), EngineError> {
    let path = lock(inner).store.path().to_path_buf();
    vinemix_platform::physical_path(&path)
        .map(|_| ())
        .map_err(|_| message("Cannot verify the physical settings location. Workspace changes are paused."))
}

fn physical_settings_path(store: &ConfigurationStore) -> Option<String> {
    store.physical_path().ok().map(|p| p.to_string_lossy().into_owned())
}

fn applications_wanted(inner: &Inner) -> bool {
    (inner.created.elapsed().as_millis() as u64) < inner.applications_wanted_until.load(Ordering::Acquire)
}

fn snapshot(inner: &Inner, known: Known<'_>, interest: Interest<'_>) -> Value {
    if interest.applications != Some(false) {
        let resumed = !applications_wanted(inner);
        let until = (inner.created.elapsed() + APPLICATION_INTEREST).as_millis() as u64;
        inner.applications_wanted_until.fetch_max(until, Ordering::AcqRel);
        if resumed {
            // Refresh the list now rather than at the next maintenance tick.
            inner.maintenance_wake.set();
        }
    }
    let state = lock(inner);
    let mut status = EngineStatus { audio_frames: inner.audio_frames.load(Ordering::Relaxed), ..EngineStatus::default() };
    let window = hold_window(status.audio_frames);
    let mut load = inner.processing_load.read();
    if !inner.started.load(Ordering::Acquire) || inner.stopping.load(Ordering::Acquire) {
        load.available = false;
    }
    status.processing_load = Some(load);
    // Analysers to read once the state lock is released (status index, analyser).
    let mut analysers: Vec<(usize, Arc<Spectrum>)> = Vec::new();
    let published = inner.published.load(Ordering::Acquire);
    // SAFETY: owned by `state.runtimes`, held here.
    if let Some(runtime) = unsafe { published.as_ref() } {
        let mut capture_channels = [0i32; MAXIMUM_GRAPH_NODES];
        for (i, node) in runtime.plan.nodes.iter().enumerate() {
            let meter = &runtime.meters[i];
            let mut value = NodeStatus { id: node.id.clone(), ..NodeStatus::default() };
            value.peak_left = meter.peak_left.read(window);
            value.peak_right = meter.peak_right.read(window);
            value.peak = value.peak_left.max(value.peak_right);
            value.clipped = meter.clipped.read(window) > 0.0;
            value.dynamics_frame = meter.dynamics_frame.load(Ordering::Acquire);
            value.gain_reduction_db = meter.gain_reduction_db.read(window);
            value.detector_db = meter.detector_db.read(window);
            let mut audible = !node.bypass && !node.muted;
            if let Some(edge) = node.control_edge {
                let edge = &runtime.plan.edges[edge];
                if !edge.muted && runtime.plan.nodes[edge.from].muted {
                    audible = false;
                }
            }
            if !audible {
                value.gain_reduction_db = 0.0;
                value.detector_db = -96.0;
            }
            // The FFT is on demand: skipped for an EQ whose spectrum no
            // client is showing, and run after the state lock is released.
            // The mixer keeps the analyser's input current, so a returning
            // viewer gets live data at once.
            let shown = interest.spectrum.is_none_or(|ids| ids.contains(&node.id.as_str()));
            if let Some(spectrum) = runtime.spectra[i].as_ref().filter(|_| shown) {
                analysers.push((status.nodes.len(), Arc::clone(spectrum)));
            }
            match &runtime.ports[i] {
                Some(port) => value.path = port.status(),
                None => {
                    value.path.state = "Running".into();
                    value.path.message =
                        if node.kind == GraphKind::Control { "Shared volume control".into() } else { "Processing audio".into() };
                }
            }
            capture_channels[i] = value.path.channels.min(2) as i32;
            match node.id.as_str() {
                "mic1" => {
                    status.source_peaks[0] = value.peak;
                    status.inputs[0] = value.path.clone();
                }
                "mic2" => {
                    status.source_peaks[1] = value.peak;
                    status.inputs[1] = value.path.clone();
                }
                "app-input" => {
                    status.source_peaks[2] = value.peak;
                    status.inputs[2] = value.path.clone();
                }
                "main-output-1" => status.outputs[0] = value.path.clone(),
                "main-output-2" => status.outputs[1] = value.path.clone(),
                "virtual-output" => status.outputs[2] = value.path.clone(),
                "mix-a" => {
                    status.peak_a = value.peak;
                    status.clip_a = value.clipped;
                }
                "mix-b" => {
                    status.peak_b = value.peak;
                    status.clip_b = value.clipped;
                }
                _ => {}
            }
            status.nodes.push(value);
        }
        let channels = graph_signal_channels(&runtime.plan, &capture_channels);
        for (node, channels) in status.nodes.iter_mut().zip(channels) {
            node.channels = channels;
        }
    }
    // Everything that needs the state lock is copied out here; the JSON is
    // built after the lock is released, so configure and maintenance never
    // wait on serialisation.
    let configuration_token = format!("c{:x}-{:x}", inner.token_seed, state.configuration_generation);
    let configuration = (known.configuration != Some(configuration_token.as_str())).then(|| state.configuration.clone());
    let settings_path = state.store.path().to_string_lossy().into_owned();
    let warning = state.warning.clone();
    let settings_state = state.store.load_state().as_str();
    drop(state);
    // The analysers are shared with the runtime by reference count, so they
    // stay valid here even if that runtime has since been retired.
    for (index, spectrum) in analysers {
        let mut consumer = spectrum.consumer.lock().unwrap_or_else(|e| e.into_inner());
        let view = consumer.read();
        let value = &mut status.nodes[index];
        value.spectrum_frame = view.frame;
        value.spectrum_revision = view.revision;
        if view.frame != 0 {
            value.spectrum_db = view.db.to_vec();
        }
    }
    let (inventory_token, lists) = {
        let inventory = inner.inventory.lock().unwrap_or_else(|e| e.into_inner());
        let token = format!("i{:x}-{:x}", inner.token_seed, inventory.generation);
        let lists = (known.inventory != Some(token.as_str())).then(|| (inventory.endpoints.clone(), inventory.applications.clone()));
        (token, lists)
    };
    let physical = inner.physical_settings.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let mut builder = ObjectBuilder::new();
    if let Some(configuration) = &configuration {
        builder = builder.set(field::CONFIGURATION, configuration.to_json());
    }
    if let Some((endpoints, applications)) = &lists {
        builder = builder
            .set(field::ENDPOINTS, serde_json::to_value(endpoints).unwrap_or(Value::Null))
            .set(field::APPLICATIONS, serde_json::to_value(applications).unwrap_or(Value::Null));
    }
    builder
        .set(field::TOKENS, serde_json::json!({part::CONFIGURATION: configuration_token, part::INVENTORY: inventory_token}))
        .set(field::ENGINE_PID, std::process::id())
        .set(field::EXECUTABLE_PATH, vinemix_platform::current_executable())
        .set(field::ENGINE_PROTOCOL_VERSION, vinemix_ipc::VERSION)
        .set(field::ENGINE_VERSION, vinemix_platform::release::VERSION)
        .set(field::DISPLAY_VERSION, vinemix_platform::release::DISPLAY_VERSION)
        .set(field::PHYSICAL_SETTINGS_PATH, physical)
        .set(field::APP_CAPTURE_AVAILABLE, process_capture_available())
        .set(field::STATUS, serde_json::to_value(&status).unwrap_or(Value::Null))
        .set(field::SETTINGS_PATH, settings_path.clone())
        .set(field::LOG_PATH, inner.log.path().to_string_lossy().into_owned())
        .set(field::WARNING, warning)
        .set(field::SETTINGS_STATE, settings_state)
        .set(field::BACKUP_PATH, format!("{settings_path}.bak"))
        .build()
}

type Block = [Frame; QUANTUM_FRAMES];

fn output_sample(sample: f64) -> f32 {
    if sample.is_finite() { sample.clamp(-1.0, 1.0) as f32 } else { 0.0 }
}

#[cfg(test)]
mod output_tests {
    #[test]
    fn endpoint_samples_are_finite_and_bounded() {
        for sample in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert_eq!(super::output_sample(sample), 0.0);
        }
        for sample in [-2.0, -0.25, 0.5, 2.0] {
            assert_eq!(super::output_sample(sample), sample.clamp(-1.0, 1.0) as f32);
        }
    }
}

/// The mixer thread.
fn mix_loop(inner: &Inner) {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{
        CancelWaitableTimer, CreateWaitableTimerExW, CreateWaitableTimerW, SetWaitableTimer, WaitForMultipleObjects,
        CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, INFINITE, TIMER_ALL_ACCESS,
    };
    let _mmcss = vinemix_wasapi::worker::mmcss_task("Pro Audio");
    // SAFETY: timer handle owned and closed at the end of the loop.
    let timer = unsafe {
        CreateWaitableTimerExW(None, windows::core::PCWSTR::null(), CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS.0)
            .or_else(|_| CreateWaitableTimerW(None, false, windows::core::PCWSTR::null()))
    };
    let Ok(timer) = timer else {
        request_stop(inner);
        return;
    };
    let frequency = qpc_frequency();
    let mut now = qpc();
    let ticks_per_block = frequency * QUANTUM_FRAMES as i64 / i64::from(SAMPLE_RATE);
    let mut clock = MixClock::new(ticks_per_block, now);
    let mut previous = now;
    let mut processing_load = crate::processing_load::ProcessingLoadMonitor::default();
    let mut previous_processing_end = now;
    let waits = [inner.stop_event.handle(), timer];
    let mut active: *mut Runtime = std::ptr::null_mut();
    let mut fading: *mut Runtime = std::ptr::null_mut();
    let mut fade_remaining: u32 = 0;
    let mut input: Box<[Block; MAXIMUM_GRAPH_NODES * 2]> = Box::new([[Frame::SILENT; QUANTUM_FRAMES]; MAXIMUM_GRAPH_NODES * 2]);
    let mut input_ports: [*const Port; MAXIMUM_GRAPH_NODES * 2] = [std::ptr::null(); MAXIMUM_GRAPH_NODES * 2];
    let mut output_ports: [*const Port; MAXIMUM_GRAPH_NODES * 2] = [std::ptr::null(); MAXIMUM_GRAPH_NODES * 2];
    let mut mixed: Block = [Frame::SILENT; QUANTUM_FRAMES];
    while !inner.stopping.load(Ordering::Acquire) {
        now = qpc();
        let quantum_start = now;
        let gap = classify_gap(now - previous, frequency);
        previous = now;
        let desired = inner.published.load(Ordering::Acquire);
        if fading.is_null() && !desired.is_null() && desired != active {
            if !active.is_null() {
                // SAFETY: `active` and `desired` are distinct live runtimes:
                // neither generation has been acknowledged as retired.
                let (old, new) = unsafe { (&*active, &*desired) };
                if Arc::ptr_eq(&old.processor, &new.processor) {
                    // A parameter edit: same nodes, cables and streams, and
                    // the processor both runtimes share already holds all the
                    // state. Nothing is adopted and nothing fades.
                    // SAFETY: the mixer is the only user of the processor.
                    unsafe { new.processor.get().retarget(&old.plan, &new.plan) };
                } else {
                    let mut changed = !same_graph_topology(&old.plan, &new.plan);
                    // Device/channel/app changes keep ids but the old stream must
                    // still fade out locally.
                    if !changed {
                        'outer: for (i, node) in new.plan.nodes.iter().enumerate() {
                            for (j, other) in old.plan.nodes.iter().enumerate() {
                                if node.id == other.id && !same_port(&new.ports[i], &old.ports[j]) {
                                    changed = true;
                                    break 'outer;
                                }
                            }
                        }
                    }
                    // SAFETY: the mixer is the only user of both processors.
                    unsafe { new.processor.get().adopt(old.processor.get(), &old.plan, &new.plan, changed) };
                    if changed {
                        fading = active;
                        fade_remaining = 480;
                    }
                }
            }
            active = desired;
        }
        if gap != Gap::None {
            // A long idle or suspend gap re-primes telemetry, keeping totals.
            // Long work itself keeps accumulating overload evidence even when
            // the audio recovery path rebases its clock.
            if processing_load.reset_after_idle(quantum_start, previous_processing_end, frequency) {
                inner.processing_load.publish(&processing_load.read());
            }
            for runtime in [active, fading] {
                // SAFETY: live runtimes, see above.
                let Some(runtime) = (unsafe { runtime.as_ref() }) else { continue };
                if std::ptr::eq(runtime, active) {
                    // Only the active graph publishes spectra; shared
                    // analysers are cleared once, even during a crossfade.
                    for spectrum in runtime.spectra.iter().flatten() {
                        let revision = inner.spectrum_revision.fetch_add(1, Ordering::Relaxed) + 1;
                        // SAFETY: mixer-only producer.
                        unsafe { spectrum.producer.get().reset(revision) };
                    }
                }
                // SAFETY: mixer-only processor.
                unsafe { runtime.processor.get().reset() };
                for meter in &runtime.meters {
                    meter.gain_reduction_db.clear();
                    meter.detector_db.clear();
                    meter.dynamics_frame.store(0, Ordering::Release);
                }
                for (i, port) in runtime.ports.iter().enumerate() {
                    let Some(port) = port else { continue };
                    if runtime.plan.nodes[i].kind.is_source() {
                        if let Some(consumer) = &port.consumer {
                            // SAFETY: mixer-only consumer and reader.
                            unsafe {
                                consumer.get().clear();
                                port.reader.get().reset();
                            }
                        }
                    } else if let Some(producer) = &port.producer {
                        // SAFETY: mixer-only producer.
                        unsafe { producer.get().request_clear() };
                    }
                }
            }
            clock.reset(now);
            if gap == Gap::Resume {
                inner.resume_requested.store(true, Ordering::Release);
            }
        }
        let processing_transition = !fading.is_null();
        let mut captured = 0usize;
        let mut rendered = 0usize;
        let frame_end = inner.audio_frames.load(Ordering::Relaxed) + QUANTUM_FRAMES as u64;
        let window = hold_window(frame_end);
        for runtime_pointer in [active, fading] {
            // SAFETY: live runtime, see above.
            let Some(runtime) = (unsafe { runtime_pointer.as_ref() }) else { continue };
            let mut slots = [usize::MAX; MAXIMUM_GRAPH_NODES];
            for (i, port) in runtime.ports.iter().enumerate() {
                let Some(port) = port else { continue };
                if !runtime.plan.nodes[i].kind.is_source() {
                    continue;
                }
                let pointer = Arc::as_ptr(port);
                let slot = input_ports[..captured].iter().position(|&p| p == pointer).unwrap_or(captured);
                if slot == captured {
                    input_ports[captured] = pointer;
                    captured += 1;
                    let block = &mut input[slot];
                    block.fill(Frame::SILENT);
                    let Some(consumer) = &port.consumer else { continue };
                    // SAFETY: mixer-only consumer and reader.
                    let (consumer, reader) = unsafe { (consumer.get(), port.reader.get()) };
                    if let Some(device) = &port.device {
                        // Acquire readiness before reading its published period.
                        let ready = device.ready();
                        let period = device.period_frames() as usize;
                        let reserve = device.target_queue_frames() as usize;
                        reader.read(consumer, block, ready, period, reserve);
                    } else if port.ready() {
                        // Process loopback keeps its separate delivery policy.
                        if consumer.size() > SAMPLE_RATE as usize / 10 {
                            consumer.clear();
                        }
                        consumer.pop(block);
                    } else {
                        consumer.clear();
                    }
                }
                slots[i] = slot;
            }
            let views: [&[Frame]; MAXIMUM_GRAPH_NODES] =
                std::array::from_fn(|i| if slots[i] != usize::MAX { &input[slots[i]][..] } else { &[][..] });
            // SAFETY: mixer-only processor.
            let processor = unsafe { runtime.processor.get() };
            processor.process(&runtime.plan, &views, true);
            if runtime_pointer == active {
                for (i, node) in runtime.plan.nodes.iter().enumerate() {
                    let meter = processor.meter(i);
                    let target = &runtime.meters[i];
                    target.peak_left.raise(window, meter.peak_left);
                    target.peak_right.raise(window, meter.peak_right);
                    if meter.clipped {
                        target.clipped.raise(window, 1.0);
                    }
                    if node.kind.has_dynamics_meter() {
                        // Hold brief consonant peaks between UI polls; they
                        // age out, so this is never a historical maximum.
                        target.gain_reduction_db.raise(window, meter.gain_reduction_db);
                        target.detector_db.raise(window, meter.detector_db);
                        target.dynamics_frame.store(frame_end, Ordering::Release);
                    }
                    if let Some(spectrum) = &runtime.spectra[i] {
                        // SAFETY: mixer-only producer.
                        unsafe { spectrum.producer.get().push(processor.output(i), frame_end) };
                    }
                }
            }
        }
        // Capture is read once per worker and fanned out. Topology edits
        // crossfade old and new graphs for 10 ms; a sink gets one write even
        // when both graphs use the same worker.
        for runtime_pointer in [active, fading] {
            // SAFETY: live runtime.
            let Some(runtime) = (unsafe { runtime_pointer.as_ref() }) else { continue };
            for (i, port) in runtime.ports.iter().enumerate() {
                let Some(port) = port else { continue };
                if !runtime.plan.nodes[i].kind.is_sink() {
                    continue;
                }
                let pointer = Arc::as_ptr(port);
                if output_ports[..rendered].contains(&pointer) {
                    continue;
                }
                output_ports[rendered] = pointer;
                rendered += 1;
                let Some(producer) = &port.producer else { continue };
                // SAFETY: mixer-only producer.
                let producer = unsafe { producer.get() };
                if !port.ready() {
                    if !producer.clear_pending() {
                        producer.request_clear();
                    }
                    continue;
                }
                let mut current: [&[Frame]; MAXIMUM_GRAPH_NODES] = [&[]; MAXIMUM_GRAPH_NODES];
                let mut old: [&[Frame]; MAXIMUM_GRAPH_NODES] = [&[]; MAXIMUM_GRAPH_NODES];
                let (mut current_count, mut old_count) = (0usize, 0usize);
                // SAFETY: live runtimes; outputs are read-only here.
                if let Some(active) = unsafe { active.as_ref() } {
                    // SAFETY: only this (mixer) thread touches a published
                    // runtime's processor, and this quantum's processing has
                    // finished: the outputs are only read from here on.
                    let processor = unsafe { &*active.processor.as_ptr() };
                    for (n, other) in active.ports.iter().enumerate() {
                        if other.as_ref().is_some_and(|o| Arc::as_ptr(o) == pointer) {
                            current[current_count] = processor.output(n);
                            current_count += 1;
                        }
                    }
                }
                // SAFETY: as above.
                if let Some(fading) = unsafe { fading.as_ref() } {
                    // SAFETY: as for the active runtime's processor above.
                    let processor = unsafe { &*fading.processor.as_ptr() };
                    for (n, other) in fading.ports.iter().enumerate() {
                        if other.as_ref().is_some_and(|o| Arc::as_ptr(o) == pointer) {
                            old[old_count] = processor.output(n);
                            old_count += 1;
                        }
                    }
                }
                let mut clipped = false;
                for (frame, out) in mixed.iter_mut().enumerate() {
                    let weight = if fading.is_null() {
                        1.0f32
                    } else {
                        1.0 - (fade_remaining - frame as u32 - 1) as f32 / 480.0
                    };
                    let (mut left, mut right, mut previous_left, mut previous_right) = (0.0f64, 0.0f64, 0.0f64, 0.0f64);
                    for buffer in &current[..current_count] {
                        left += f64::from(buffer[frame].left);
                        right += f64::from(buffer[frame].right);
                    }
                    for buffer in &old[..old_count] {
                        previous_left += f64::from(buffer[frame].left);
                        previous_right += f64::from(buffer[frame].right);
                    }
                    let weight = f64::from(weight);
                    left = left * weight + previous_left * (1.0 - weight);
                    right = right * weight + previous_right * (1.0 - weight);
                    clipped = clipped || left.abs() > 1.0 || right.abs() > 1.0;
                    // Clamp only the final endpoint sum; contributions may cancel.
                    *out = Frame::new(output_sample(left), output_sample(right));
                }
                // SAFETY: live runtime.
                if let (true, Some(active)) = (clipped, unsafe { active.as_ref() }) {
                    for (n, other) in active.ports.iter().enumerate() {
                        if other.as_ref().is_some_and(|o| Arc::as_ptr(o) == pointer) {
                            active.meters[n].clipped.raise(window, 1.0);
                        }
                    }
                }
                if producer.size() > SAMPLE_RATE as usize / 10 {
                    producer.request_clear();
                }
                producer.push(&mixed);
            }
        }
        if !fading.is_null() {
            fade_remaining -= QUANTUM_FRAMES as u32;
            if fade_remaining == 0 {
                fading = std::ptr::null_mut();
            }
        }
        if !active.is_null() && fading.is_null() {
            // SAFETY: live runtime.
            let generation = unsafe { (*active).generation };
            acknowledge(&inner.active_generation, &inner.retire_wake, generation);
        }
        inner.audio_frames.fetch_add(QUANTUM_FRAMES as u64, Ordering::Relaxed);
        now = qpc();
        // The interval covers adoption and reset, capture, both graphs during
        // a fade, meters and output dispatch; timer waits are excluded.
        previous_processing_end = now;
        if !active.is_null() {
            let old_state = processing_load.state();
            let old_transition = processing_load.transition_active();
            let valid = processing_load.observe_ticks(quantum_start, now, clock.completion_deadline(), frequency, processing_transition);
            if !valid
                || processing_load.window_samples() == 1
                || processing_load.sample_count() % crate::processing_load::ProcessingLoadMonitor::PUBLICATION_SAMPLES == 0
                || old_state != processing_load.state()
                || old_transition != processing_transition
            {
                inner.processing_load.publish(&processing_load.read());
            }
        }
        let next = clock.advance(now);
        if next <= now {
            continue;
        }
        let due = -((next - now) * 10_000_000 / frequency).max(1);
        // SAFETY: valid timer handle and due time.
        if unsafe { SetWaitableTimer(timer, &due, 0, None, None, false) }.is_err() {
            request_stop(inner);
            break;
        }
        // SAFETY: valid handles.
        let wait = unsafe { WaitForMultipleObjects(&waits, false, INFINITE) };
        if !continue_after_wait(inner, wait) {
            break;
        }
    }
    // SAFETY: timer created above.
    unsafe {
        let _ = CancelWaitableTimer(timer);
        let _ = CloseHandle(timer);
    }
}

/// What the time since the previous quantum (normally 5 ms) says happened.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Gap {
    None,
    /// The mixer was held up: what is queued and remembered is stale and is
    /// primed again, but the streams themselves kept running.
    Hitch,
    /// Long enough to be the machine sleeping: streams that did not come
    /// back are also reopened.
    Resume,
}

/// A debugger pause or a scheduling hitch is over in well under this; a
/// sleep and wake is not.
const RESUME_GAP_SECONDS: i64 = 2;

fn classify_gap(ticks: i64, frequency: i64) -> Gap {
    if ticks > frequency * RESUME_GAP_SECONDS {
        Gap::Resume
    } else if ticks > frequency / 4 {
        Gap::Hitch
    } else {
        Gap::None
    }
}

/// Whether the mixer runs another quantum after its wait returned `wait`.
/// The timer is the next quantum and the stop event a clean exit. Anything
/// else leaves no mixer, so the engine stops instead of running silent.
fn continue_after_wait(inner: &Inner, wait: windows::Win32::Foundation::WAIT_EVENT) -> bool {
    use windows::Win32::Foundation::{WAIT_EVENT, WAIT_OBJECT_0};
    if wait == WAIT_EVENT(WAIT_OBJECT_0.0 + 1) {
        return true;
    }
    if wait != WAIT_OBJECT_0 {
        inner.log.write(&format!("The mixer's wait failed (0x{:x}); the audio engine is stopping.", wait.0));
        request_stop(inner);
    }
    false
}

/// The mixer now runs `generation` alone. Moving to a newer runtime wakes
/// maintenance: a stream of the runtime left behind may hold a device that
/// its replacement is waiting to open in another mode (shared or Direct).
fn acknowledge(active_generation: &AtomicU64, retire_wake: &vinemix_wasapi::win::Event, generation: u64) {
    if active_generation.swap(generation, Ordering::AcqRel) != generation {
        retire_wake.set();
    }
}

/// Waits for the next maintenance pass: `period`, or sooner when woken.
/// Returns false when the engine is stopping. A retire wake in between does
/// not start a pass; it only runs `retire`, so a superseded stream lets go
/// of its device within milliseconds instead of up to a whole period.
fn maintenance_wait(
    stop: &vinemix_wasapi::win::Event,
    wake: &vinemix_wasapi::win::Event,
    retire_wake: &vinemix_wasapi::win::Event,
    period: std::time::Duration,
    mut retire: impl FnMut(),
) -> bool {
    use vinemix_wasapi::win::{wait_any, Wait};
    let waits = [stop.handle(), wake.handle(), retire_wake.handle()];
    let deadline = std::time::Instant::now() + period;
    loop {
        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        match wait_any(&waits, remaining.as_millis() as u32) {
            Wait::Signalled(0) => return false,
            Wait::Signalled(2) => retire(),
            _ => return true,
        }
    }
}

fn same_port(a: &Option<Arc<Port>>, b: &Option<Arc<Port>>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => Arc::ptr_eq(a, b),
        (None, None) => true,
        _ => false,
    }
}

/// A short, non-reversible token for an opaque Windows identifier, so the
/// log shows whether two identifiers are equal without recording them.
fn identity_token(value: &str) -> String {
    use std::hash::{Hash, Hasher};
    if value.is_empty() {
        return "none".into();
    }
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    value.hash(&mut hasher);
    format!("{:08x}", hasher.finish() as u32)
}

/// One line describing how a saved device binding resolves in `devices`:
/// what was saved, what matched and how, and how many active endpoints merely
/// share its name. Identifiers appear only as tokens and names not at all.
/// Written when it changes, this is the before/during/after record of a
/// device being switched off and on (RUST-REV-041).
fn identity_summary(node: &GraphNode, devices: &[Endpoint]) -> Option<String> {
    let direction = match node.kind.as_str() {
        "microphone" | "virtualInput" => "capture",
        "output" | "virtualOutput" => "render",
        _ => return None,
    };
    if !node.device.assigned() {
        return None;
    }
    let saved = format!("saved id#{} stable#{}", identity_token(&node.device.id), identity_token(&node.device.stable_id));
    let record = match identity::exact(devices, &node.device, direction) {
        Some(endpoint) => format!("saved-id record {} stable#{}", endpoint.state, identity_token(&endpoint.stable_id)),
        None => "saved-id record absent".into(),
    };
    let outcome = match identity::resolve(devices, &node.device, direction) {
        identity::Resolution::Active(endpoint, matched) => {
            format!("resolved by {} to id#{} stable#{}", matched.as_str(), identity_token(&endpoint.id), identity_token(&endpoint.stable_id))
        }
        identity::Resolution::Ambiguous => "unresolved: several active endpoints share the stable ID".into(),
        identity::Resolution::Unresolved => "unresolved: no active endpoint has the saved identity".into(),
    };
    let resolved_id = identity::resolve(devices, &node.device, direction).active().map(|e| e.id.as_str());
    let same_name = devices
        .iter()
        .filter(|e| {
            e.direction == direction
                && e.state == "Active"
                && Some(e.id.as_str()) != resolved_id
                && !node.device.name.is_empty()
                && e.name.eq_ignore_ascii_case(&node.device.name)
        })
        .count();
    Some(format!("{direction} {saved}; {record}; {outcome}; other active endpoints with the saved name: {same_name}"))
}

fn maintenance_loop(inner: &Inner) {
    let mut last_states: HashMap<String, String> = HashMap::new();
    let mut last_identities: HashMap<String, String> = HashMap::new();
    while !inner.stopping.load(Ordering::Acquire) {
        if inner.resume_requested.swap(false, Ordering::AcqRel) {
            reopen(inner, Reopen::Faulted);
        }
        let devices = inner.catalog.enumerate();
        // The application list only feeds the desktop's pickers and notices
        // (capture workers find their own process): enumerate processes and
        // audio sessions only while a client wants it.
        let applications = applications_wanted(inner).then(enumerate_audio_applications);
        {
            let mut inventory = inner.inventory.lock().unwrap_or_else(|e| e.into_inner());
            let applications_changed = applications.as_ref().is_some_and(|list| *list != inventory.applications);
            if inventory.endpoints != devices || applications_changed {
                inventory.endpoints = devices;
                if let Some(applications) = applications {
                    inventory.applications = applications;
                }
                inventory.generation += 1;
            }
        }
        {
            // Outside the state lock's critical path: resolving the physical
            // location opens the settings file.
            let physical = {
                let state = lock(inner);
                state.store.path().to_path_buf()
            };
            let resolved = vinemix_platform::physical_path(&physical).ok().map(|p| p.to_string_lossy().into_owned());
            *inner.physical_settings.lock().unwrap_or_else(|e| e.into_inner()) = resolved;
        }
        // Written once the state lock is released.
        let mut log: Vec<String> = Vec::new();
        {
            // A configure that is writing the settings file holds `commit`
            // without the state lock; its runtime is published when the
            // write ends, so the outputs are reconciled on the next pass.
            let committing = match inner.commit.try_lock() {
                Ok(guard) => Some(guard),
                Err(std::sync::TryLockError::Poisoned(error)) => Some(error.into_inner()),
                Err(std::sync::TryLockError::WouldBlock) => None,
            };
            let mut state = lock(inner);
            retire(inner, &mut state);
            {
                let inventory = inner.inventory.lock().unwrap_or_else(|e| e.into_inner());
                last_identities.retain(|id, _| state.configuration.graph.nodes.iter().any(|n| &n.id == id));
                for node in &state.configuration.graph.nodes {
                    let Some(summary) = identity_summary(node, &inventory.endpoints) else {
                        last_identities.remove(&node.id);
                        continue;
                    };
                    if last_identities.get(&node.id) != Some(&summary) {
                        log.push(format!("Device identity {}: {summary}", node.id));
                        last_identities.insert(node.id.clone(), summary);
                    }
                }
            }
            if committing.is_some() {
                refresh_output_ports(inner, &mut state, &mut log);
            }
            let published = inner.published.load(Ordering::Acquire);
            // SAFETY: owned by `state.runtimes`, held here.
            if let Some(runtime) = unsafe { published.as_ref() } {
                last_states.retain(|id, _| runtime.plan.nodes.iter().any(|n| &n.id == id));
                for (i, port) in runtime.ports.iter().enumerate() {
                    let Some(port) = port else { continue };
                    let state = port.status();
                    let summary = format!("{}: {}", state.state, state.message);
                    let id = &runtime.plan.nodes[i].id;
                    if last_states.get(id) != Some(&summary) {
                        log.push(format!("Node {id} {summary}"));
                        last_states.insert(id.clone(), summary);
                    }
                }
            }
        }
        dispose(inner);
        for line in &log {
            inner.log.write(line);
        }
        let period = std::time::Duration::from_secs(1);
        let retire_now = || {
            retire(inner, &mut lock(inner));
            dispose(inner);
        };
        if !maintenance_wait(&inner.stop_event, &inner.maintenance_wake, &inner.retire_wake, period, retire_now) {
            break;
        }
    }
}

#[cfg(test)]
mod identity_log_tests {
    use super::*;

    /// AUD-02: the runtime the mixer has just left is retired when the mixer
    /// says so, not at the next one-second maintenance pass, so a stream
    /// that is changing mode gets its device back promptly.
    #[test]
    fn a_superseded_runtime_is_retired_as_soon_as_the_mixer_leaves_it() {
        use std::time::{Duration, Instant};
        use vinemix_wasapi::win::Event;
        let (stop, wake, retire_wake) = (Event::new(true).unwrap(), Event::new(false).unwrap(), Event::new(false).unwrap());
        let active = AtomicU64::new(1);
        // Staying on the same runtime wakes nobody.
        acknowledge(&active, &retire_wake, 1);
        assert!(!retire_wake.wait(0));
        let period = Duration::from_secs(30);
        let started = Instant::now();
        let mut retired = Vec::new();
        let finished = std::thread::scope(|scope| {
            scope.spawn(|| {
                std::thread::sleep(Duration::from_millis(60));
                acknowledge(&active, &retire_wake, 2);
            });
            maintenance_wait(&stop, &wake, &retire_wake, period, || {
                retired.push((active.load(Ordering::Acquire), started.elapsed()));
                // End the wait; a real pass would follow up to a period later.
                wake.set();
            })
        });
        assert!(finished, "woken for a pass, not stopped");
        assert_eq!(retired.len(), 1);
        assert_eq!(retired[0].0, 2, "retired once the mixer had moved on");
        assert!(retired[0].1 < Duration::from_secs(5), "{:?}", retired[0].1);
        // Stopping ends the wait and the loop.
        stop.set();
        assert!(!maintenance_wait(&stop, &wake, &retire_wake, period, || panic!("nothing to retire")));
    }

    fn endpoint(id: &str, stable: &str, state: &str) -> Endpoint {
        Endpoint { id: id.into(), stable_id: stable.into(), name: "Example Headset".into(), direction: "render".into(), state: state.into(), ..Endpoint::default() }
    }

    /// ISSUE-063: Direct on one Listening output selects exclusive playback
    /// for every output node on that device, and for nothing else.
    #[test]
    fn direct_output_selects_exclusive_playback_for_the_whole_device() {
        let devices = [endpoint("{phones}", "stable-phones", "Active"), endpoint("{speakers}", "stable-speakers", "Active")];
        let output = |id: &str, endpoint_id: &str, stable: &str| {
            let mut node = GraphNode::new(id, "output", "", 0.0, 0.0);
            node.device = DeviceBinding { id: endpoint_id.into(), stable_id: stable.into(), name: "Example".into(), channel: -1 };
            node
        };
        let mut nodes =
            vec![output("a", "{phones}", "stable-phones"), output("b", "{phones}", "stable-phones"), output("c", "{speakers}", "stable-speakers")];
        let transports = |nodes: &[GraphNode]| -> Vec<String> {
            let direct = direct_endpoints(nodes, &devices);
            nodes.iter().map(|n| resolve_output(n, &devices, &direct).transport).collect()
        };
        assert_eq!(transports(&nodes), ["listening", "listening", "listening"], "shared playback unless asked");
        nodes[1].direct = true;
        assert_eq!(direct_endpoints(&nodes, &devices), ["{phones}"]);
        assert_eq!(transports(&nodes), [LISTENING_DIRECT, LISTENING_DIRECT, "listening"]);
        // The stream for that device is a different one, so it reopens.
        let shared = resolve_output(&nodes[0], &devices, &[]);
        let direct = resolve_output(&nodes[0], &devices, &["{phones}".to_owned()]);
        assert_eq!(shared.endpoint_id, direct.endpoint_id);
        assert_ne!(shared, direct);
        // A device that is away keeps the request for when it returns.
        let mut away = output("d", "{gone}", "stable-gone");
        away.direct = true;
        nodes.push(away);
        assert_eq!(direct_endpoints(&nodes, &devices), ["{phones}"]);
        let target = resolve_output(&nodes[3], &devices, &direct_endpoints(&nodes, &devices));
        assert!(target.endpoint_id.is_empty());
        assert_eq!(target.transport, LISTENING_DIRECT);
        // A Virtual output is exclusive already and ignores the setting.
        let mut vac = endpoint("{line}", "stable-line", "Active");
        vac.transport = "vacLite".into();
        let mut send = GraphNode::new("v", "virtualOutput", "", 0.0, 0.0);
        send.device = DeviceBinding { id: "{line}".into(), stable_id: "stable-line".into(), name: "Example".into(), channel: -1 };
        send.direct = true;
        assert!(direct_endpoints(std::slice::from_ref(&send), std::slice::from_ref(&vac)).is_empty());
        assert_eq!(resolve_output(&send, std::slice::from_ref(&vac), &["{line}".to_owned()]).transport, "vacLite");
    }

    /// The identity record distinguishes the cases RUST-REV-041 needs told
    /// apart, without containing any identifier or device name.
    #[test]
    fn identity_summary_is_anonymous_and_tells_the_cases_apart() {
        let mut node = GraphNode::new("main-output-1", "output", "Speakers", 0.0, 0.0);
        assert!(identity_summary(&node, &[]).is_none(), "unassigned nodes are not logged");
        node.device = DeviceBinding { id: "{raw-endpoint-id-A}".into(), stable_id: "raw-stable-S".into(), name: "Example Headset".into(), channel: -1 };
        let same = identity_summary(&node, &[endpoint("{raw-endpoint-id-A}", "raw-stable-S", "Active")]).unwrap();
        let replaced = identity_summary(&node, &[endpoint("{raw-endpoint-id-A}", "raw-stable-S", "Missing"), endpoint("{raw-endpoint-id-B}", "raw-stable-S", "Active")]).unwrap();
        let stranger = identity_summary(&node, &[endpoint("{raw-endpoint-id-B}", "raw-stable-T", "Active")]).unwrap();
        let ambiguous = identity_summary(&node, &[endpoint("{raw-endpoint-id-B}", "raw-stable-S", "Active"), endpoint("{raw-endpoint-id-C}", "raw-stable-S", "Active")]).unwrap();
        assert!(same.contains("resolved by endpoint ID"), "{same}");
        assert!(replaced.contains("saved-id record Missing") && replaced.contains("resolved by stable ID"), "{replaced}");
        assert!(stranger.contains("saved-id record absent") && stranger.contains("unresolved: no active endpoint") && stranger.ends_with("saved name: 1"), "{stranger}");
        assert!(ambiguous.contains("several active endpoints share"), "{ambiguous}");
        for line in [&same, &replaced, &stranger, &ambiguous] {
            assert!(!line.contains("raw-") && !line.contains("Example"), "identifiers and names stay out of the log: {line}");
        }
        // Equal identifiers give equal tokens; different ones differ.
        assert_eq!(identity_token("{raw-endpoint-id-A}"), identity_token("{raw-endpoint-id-A}"));
        assert_ne!(identity_token("{raw-endpoint-id-A}"), identity_token("{raw-endpoint-id-B}"));
        assert_eq!(identity_token(""), "none");
    }
}

#[cfg(test)]
mod robustness_tests {
    use super::*;
    use std::sync::mpsc::channel;
    use std::time::Duration;

    fn test_engine(name: &str) -> (Engine, PathBuf) {
        let directory = std::env::temp_dir().join(format!("vinemix-engine-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&directory);
        std::fs::create_dir_all(&directory).unwrap();
        (Engine::new(Some(directory.join("settings.json"))).unwrap(), directory)
    }

    fn current(engine: &Engine) -> (Configuration, u64) {
        let configuration = lock(&engine.inner).configuration.clone();
        let revision = configuration.revision;
        (configuration, revision)
    }

    /// AUD-03: a stream whose driver hangs while it is being stopped holds
    /// up the maintenance thread only. Edits and snapshots carry on, so the
    /// desktop never mistakes the engine for stalled and ends it.
    #[test]
    fn a_control_request_completes_while_a_stream_teardown_is_blocked() {
        struct Hangs(std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>);
        impl Drop for Hangs {
            fn drop(&mut self) {
                let _ = self.0.send(());
                let _ = self.1.recv();
            }
        }
        let (engine, directory) = test_engine("teardown");
        let (entered, has_entered) = channel();
        let (release, released) = channel();
        discard(&engine.inner, Box::new(Hangs(entered, released)));
        let outcome = std::thread::scope(|scope| {
            // What maintenance does with a retired runtime.
            scope.spawn(|| dispose(&engine.inner));
            has_entered.recv_timeout(Duration::from_secs(10)).expect("the teardown began");
            let (done, finished) = channel();
            let engine = &engine;
            scope.spawn(move || {
                let (configuration, revision) = current(engine);
                let configured = engine.configure(configuration, revision, true);
                let seen = engine.snapshot()["configuration"]["revision"].as_u64();
                let _ = done.send((configured, seen, revision));
            });
            let outcome = finished.recv_timeout(Duration::from_secs(10));
            // Released either way, so a regression fails instead of hanging.
            release.send(()).unwrap();
            outcome
        });
        let (configured, seen, revision) = outcome.expect("control requests do not wait for a stream that is stopping");
        assert_eq!(configured, Ok(()));
        assert_eq!(seen, Some(revision + 1));
        drop(engine);
        let _ = std::fs::remove_dir_all(directory);
    }

    /// AUD-03: the durable settings write happens between two short holds
    /// of the state lock, not inside one.
    #[test]
    fn the_settings_file_is_written_with_the_state_lock_released() {
        let (engine, directory) = test_engine("write");
        let (configuration, revision) = current(&engine);
        let mut lock_was_free = false;
        let written = engine.configure_with(configuration.clone(), revision, true, |pending| {
            lock_was_free = engine.inner.state.try_lock().is_ok();
            // Nothing is committed until the file is.
            assert_eq!(engine.revision(), revision);
            pending.write()
        });
        assert_eq!(written, Ok(()));
        assert!(lock_was_free, "snapshots and maintenance would have waited for the disk");
        assert_eq!(engine.revision(), revision + 1);
        let saved: Value = serde_json::from_slice(&std::fs::read(directory.join("settings.json")).unwrap()).unwrap();
        assert_eq!(saved["revision"], revision + 1);
        // A failed write changes nothing and can be retried.
        let failed = engine.configure_with(configuration, revision + 1, true, |_| Err(StoreError { message: "disk".into(), write: true }));
        assert_eq!(failed, Err(EngineError::SettingsWrite("disk".into())));
        assert_eq!(engine.revision(), revision + 1);
        let (configuration, revision) = current(&engine);
        assert_eq!(engine.configure(configuration, revision, true), Ok(()));
        drop(engine);
        let _ = std::fs::remove_dir_all(directory);
    }

    /// AUD-05: a single 300 ms hold-up primes the mixer again but is not a
    /// wake from sleep, and after a real one only a stream that did not come
    /// back is reopened.
    #[test]
    fn a_single_300_ms_gap_does_not_reopen_healthy_streams() {
        let frequency = 10_000_000;
        let milliseconds = |value: i64| value * frequency / 1000;
        assert_eq!(classify_gap(milliseconds(5), frequency), Gap::None);
        assert_eq!(classify_gap(milliseconds(250), frequency), Gap::None);
        assert_eq!(classify_gap(milliseconds(300), frequency), Gap::Hitch);
        assert_eq!(classify_gap(milliseconds(2000), frequency), Gap::Hitch);
        assert_eq!(classify_gap(milliseconds(2001), frequency), Gap::Resume);
        assert_eq!(classify_gap(milliseconds(8 * 3600 * 1000), frequency), Gap::Resume);
        for healthy in ["Running", "Priming", "Opening", "Resolving", "Unassigned", "Unsupported"] {
            assert!(!shows_fault(healthy), "{healthy}");
        }
        assert!(shows_fault("Error") && shows_fault("Waiting"));
    }

    /// AUD-11: only the stop event ends the mixer quietly. Any other wait
    /// result stops the engine, which the desktop then restarts, instead of
    /// leaving a process that looks alive and plays nothing.
    #[test]
    fn an_unexpected_mixer_wait_stops_the_engine() {
        use windows::Win32::Foundation::{WAIT_EVENT, WAIT_FAILED, WAIT_OBJECT_0};
        let (engine, directory) = test_engine("wait");
        assert!(continue_after_wait(&engine.inner, WAIT_EVENT(WAIT_OBJECT_0.0 + 1)), "the timer: next quantum");
        assert!(!continue_after_wait(&engine.inner, WAIT_OBJECT_0), "the stop event: a clean exit");
        assert!(!engine.stopping(), "nothing new to stop");
        assert!(!continue_after_wait(&engine.inner, WAIT_FAILED));
        assert!(engine.stopping());
        let log = std::fs::read_to_string(directory.join("engine.log")).unwrap();
        assert!(log.contains("The mixer's wait failed"), "{log}");
        drop(engine);
        let _ = std::fs::remove_dir_all(directory);
    }

    /// AUD-20: a peak is held for a short time, not handed to whoever asks
    /// first, so a second client sees the same meters as the first.
    #[test]
    fn reading_a_meter_does_not_take_its_peak_from_another_reader() {
        let held = Held::new(-96.0);
        assert_eq!(held.read(0), -96.0);
        held.raise(5, -12.0);
        held.raise(5, -30.0);
        assert_eq!((held.read(5), held.read(5)), (-12.0, -12.0));
        assert_eq!(held.read(4), -12.0, "the mixer may be a window ahead of a reader");
        held.raise(6, -40.0);
        assert_eq!(held.read(6), -12.0, "held through the following window");
        held.raise(7, -40.0);
        assert_eq!(held.read(7), -40.0, "then it has aged out");
        assert_eq!(held.read(9), -96.0, "and so has everything once the mixer stops writing");
        held.raise(9, -3.0);
        held.clear();
        assert_eq!(held.read(9), -96.0);

        let (engine, directory) = test_engine("meter");
        let (configuration, revision) = current(&engine);
        engine.configure(configuration, revision, false).unwrap();
        {
            let state = lock(&engine.inner);
            let meter = &state.runtimes.last().expect("a published runtime").meters[0];
            let window = hold_window(engine.inner.audio_frames.load(Ordering::Relaxed));
            meter.peak_left.raise(window, 0.5);
            meter.clipped.raise(window, 1.0);
        }
        for reader in ["first", "second"] {
            let node = engine.snapshot()["status"]["nodes"][0].clone();
            assert_eq!(node["peakLeft"], 0.5, "{reader}");
            assert_eq!(node["peak"], 0.5, "{reader}");
            assert_eq!(node["clipped"], true, "{reader}");
        }
        drop(engine);
        let _ = std::fs::remove_dir_all(directory);
    }
}
