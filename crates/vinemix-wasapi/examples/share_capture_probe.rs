//! Diagnostic for ISSUE-063: does a capture of "all system audio" receive
//! the same sound twice when an application plays through the mixer?
//!
//! `capture` is observation only. It opens two Windows process-loopback
//! captures for a few seconds and compares them in memory:
//!
//! * **system**: every application's playback except this probe's own, on
//!   every playback device. This is what a whole-screen share that excludes
//!   only itself can take.
//! * **mixer**: the playback of one process tree, given by `--engine <pid>`.
//!
//! It prints levels and where the mixer's playback lines up inside the
//! system capture. One alignment means the system capture holds the mixer's
//! copy only. A second alignment a few tens of milliseconds away means the
//! same sound is also present from another stream. No audio is written to
//! disk and nothing is played.
//!
//! `play` sends quiet white noise to one playback endpoint, for use as a
//! known source from a second terminal. It is audible wherever the mixer
//! routes that endpoint.
//!
//! ```text
//! share_capture_probe capture --engine <pid> [--seconds 8]
//! share_capture_probe play --endpoint <endpoint id> [--seconds 12] [--level-db -40]
//! ```

use std::mem::ManuallyDrop;
use std::sync::{Arc, Barrier, Mutex};
use std::time::{Duration, Instant};

use vinemix_wasapi::win::{wide, Apartment, Event};
use windows::core::{implement, Interface, HRESULT, PCWSTR};
use windows::Win32::Foundation::E_POINTER;
use windows::Win32::Media::Audio::{
    ActivateAudioInterfaceAsync, IActivateAudioInterfaceAsyncOperation, IActivateAudioInterfaceCompletionHandler,
    IActivateAudioInterfaceCompletionHandler_Impl, IAudioCaptureClient, IAudioClient, IAudioRenderClient, IMMDeviceEnumerator,
    MMDeviceEnumerator, AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY, AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED,
    AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM, AUDCLNT_STREAMFLAGS_EVENTCALLBACK, AUDCLNT_STREAMFLAGS_LOOPBACK,
    AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, AUDIOCLIENT_ACTIVATION_PARAMS, AUDIOCLIENT_ACTIVATION_PARAMS_0,
    AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK, AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS,
    PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE, PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE,
    VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK, WAVEFORMATEX,
};
use windows::Win32::System::Com::StructuredStorage::{PROPVARIANT, PROPVARIANT_0, PROPVARIANT_0_0, PROPVARIANT_0_0_0};
use windows::Win32::System::Com::{CoCreateInstance, IAgileObject, IAgileObject_Impl, BLOB, CLSCTX_ALL};
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::System::Variant::VT_BLOB;

const RATE: u32 = 48_000;
/// Widest alignment searched, in frames (250 ms).
const MAX_LAG: usize = 12_000;

fn float_stereo() -> WAVEFORMATEX {
    WAVEFORMATEX { wFormatTag: 3, nChannels: 2, nSamplesPerSec: RATE, nAvgBytesPerSec: RATE * 8, nBlockAlign: 8, wBitsPerSample: 32, cbSize: 0 }
}

/// Lives for the rest of the process: Windows reads `params` asynchronously.
struct Activation {
    completed: Event,
    result: Mutex<Option<windows::core::Result<IAudioClient>>>,
    params: AUDIOCLIENT_ACTIVATION_PARAMS,
    /// Never dropped: it points at `params`, which is not COM memory.
    variant: ManuallyDrop<PROPVARIANT>,
}

// SAFETY: written once before sharing; afterwards only the Event and Mutex change.
unsafe impl Sync for Activation {}

#[implement(IActivateAudioInterfaceCompletionHandler, IAgileObject)]
struct Handler {
    state: &'static Activation,
}

impl IAgileObject_Impl for Handler_Impl {}

impl IActivateAudioInterfaceCompletionHandler_Impl for Handler_Impl {
    fn ActivateCompleted(&self, operation: windows::core::Ref<IActivateAudioInterfaceAsyncOperation>) -> windows::core::Result<()> {
        let result = (|| -> windows::core::Result<IAudioClient> {
            let operation = operation.ok()?;
            let mut activated = HRESULT(0);
            let mut value: Option<windows::core::IUnknown> = None;
            // SAFETY: valid output pointers for the completed operation.
            unsafe { operation.GetActivateResult(&mut activated, &mut value)? };
            activated.ok()?;
            value.ok_or_else(|| windows::core::Error::from(E_POINTER))?.cast::<IAudioClient>()
        })();
        *self.state.result.lock().unwrap_or_else(|e| e.into_inner()) = Some(result);
        self.state.completed.set();
        Ok(())
    }
}

/// A started process-loopback client for `pid`'s tree, or everything but it.
fn loopback_client(pid: u32, exclude: bool) -> Result<IAudioClient, String> {
    let state: &'static mut Activation = Box::leak(Box::new(Activation {
        completed: Event::new(true).map_err(|e| e.to_string())?,
        result: Mutex::new(None),
        params: AUDIOCLIENT_ACTIVATION_PARAMS {
            ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
            Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
                ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                    TargetProcessId: pid,
                    ProcessLoopbackMode: if exclude {
                        PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE
                    } else {
                        PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE
                    },
                },
            },
        },
        variant: ManuallyDrop::new(PROPVARIANT::default()),
    }));
    let blob = BLOB { cbSize: std::mem::size_of::<AUDIOCLIENT_ACTIVATION_PARAMS>() as u32, pBlobData: (&raw mut state.params).cast() };
    state.variant = ManuallyDrop::new(PROPVARIANT {
        Anonymous: PROPVARIANT_0 {
            Anonymous: ManuallyDrop::new(PROPVARIANT_0_0 { vt: VT_BLOB, wReserved1: 0, wReserved2: 0, wReserved3: 0, Anonymous: PROPVARIANT_0_0_0 { blob } }),
        },
    });
    let state: &'static Activation = state;
    let handler: IActivateAudioInterfaceCompletionHandler = Handler { state }.into();
    // SAFETY: `state` is leaked, so the parameters outlive the activation.
    let operation = unsafe { ActivateAudioInterfaceAsync(VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK, &IAudioClient::IID, Some(&*state.variant), &handler) }
        .map_err(|e| format!("activation refused: {e}"))?;
    if !state.completed.wait(10_000) {
        return Err("activation did not complete in 10 s".into());
    }
    drop(operation);
    let client = state
        .result
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take()
        .unwrap_or_else(|| Err(E_POINTER.into()))
        .map_err(|e| format!("activation failed: {e}"))?;
    let format = float_stereo();
    // SAFETY: valid format for the duration of the call.
    unsafe {
        client.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            AUDCLNT_STREAMFLAGS_LOOPBACK | AUDCLNT_STREAMFLAGS_EVENTCALLBACK | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
            0,
            0,
            &format,
            None,
        )
    }
    .map_err(|e| format!("initialize failed: {e}"))?;
    Ok(client)
}

/// One capture, as mono samples on its own packet timeline.
#[derive(Debug, Default)]
struct Take {
    samples: Vec<f32>,
    /// Performance-counter time of the first packet, in 100 ns units (0 = none).
    first_qpc: u64,
    packets: u64,
    silent_packets: u64,
    discontinuities: u64,
    padded_frames: u64,
}

fn capture(pid: u32, exclude: bool, seconds: f64, gate: &Barrier) -> Result<Take, String> {
    let apartment = Apartment::enter();
    if !apartment.ok() {
        return Err("COM could not start".into());
    }
    let prepared = (|| -> Result<(IAudioClient, IAudioCaptureClient, Event), String> {
        let client = loopback_client(pid, exclude)?;
        let event = Event::new(false).map_err(|e| e.to_string())?;
        // SAFETY: COM calls on the initialised client.
        unsafe { client.SetEventHandle(event.handle()) }.map_err(|e| e.to_string())?;
        // SAFETY: as above.
        let service: IAudioCaptureClient = unsafe { client.GetService() }.map_err(|e| e.to_string())?;
        Ok((client, service, event))
    })();
    // Both threads reach the gate whether or not they opened, so neither hangs.
    gate.wait();
    let (client, service, event) = prepared?;
    // SAFETY: starting the initialised client.
    unsafe { client.Start() }.map_err(|e| e.to_string())?;
    let mut take = Take::default();
    let deadline = Instant::now() + Duration::from_secs_f64(seconds);
    while Instant::now() < deadline {
        event.wait(100);
        loop {
            // SAFETY: COM call on the started capture client.
            let size = unsafe { service.GetNextPacketSize() }.map_err(|e| e.to_string())?;
            if size == 0 {
                break;
            }
            let mut data: *mut u8 = std::ptr::null_mut();
            let (mut count, mut flags, mut position, mut qpc) = (0u32, 0u32, 0u64, 0u64);
            // SAFETY: valid output pointers; released below.
            unsafe { service.GetBuffer(&mut data, &mut count, &mut flags, Some(&mut position), Some(&mut qpc)) }.map_err(|e| e.to_string())?;
            take.packets += 1;
            if take.first_qpc == 0 {
                take.first_qpc = qpc;
            } else if qpc > take.first_qpc {
                // Keep gaps in the stream as silence so both takes share a clock.
                let index = ((qpc - take.first_qpc) as f64 * f64::from(RATE) / 1e7).round() as usize;
                if index > take.samples.len() + 960 && index < take.samples.len() + 2 * RATE as usize {
                    take.padded_frames += (index - take.samples.len()) as u64;
                    take.samples.resize(index, 0.0);
                }
            }
            if flags & AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY.0 as u32 != 0 {
                take.discontinuities += 1;
            }
            let silent = flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null();
            if silent {
                take.silent_packets += 1;
            }
            for i in 0..count as usize {
                let sample = if silent {
                    0.0
                } else {
                    // SAFETY: the packet holds `count` float stereo frames.
                    let (left, right) = unsafe {
                        (std::ptr::read_unaligned(data.cast::<f32>().add(2 * i)), std::ptr::read_unaligned(data.cast::<f32>().add(2 * i + 1)))
                    };
                    if left.is_finite() && right.is_finite() { (left + right) * 0.5 } else { 0.0 }
                };
                take.samples.push(sample);
            }
            // SAFETY: releasing the buffer obtained above.
            unsafe { service.ReleaseBuffer(count) }.map_err(|e| e.to_string())?;
        }
    }
    // SAFETY: stopping a started client.
    unsafe {
        let _ = client.Stop();
    }
    Ok(take)
}

fn rms_db(samples: &[f32]) -> f64 {
    if samples.is_empty() {
        return f64::NEG_INFINITY;
    }
    let energy: f64 = samples.iter().map(|&s| f64::from(s) * f64::from(s)).sum();
    10.0 * (energy / samples.len() as f64).max(1e-30).log10()
}

/// First difference: flattens music's spectrum so alignments stand out.
fn whiten(samples: &[f32]) -> Vec<f32> {
    let mut previous = 0.0f32;
    samples
        .iter()
        .map(|&s| {
            let out = s - previous;
            previous = s;
            out
        })
        .collect()
}

fn dot(a: &[f32], b: &[f32]) -> f64 {
    a.chunks(4096).zip(b.chunks(4096)).map(|(x, y)| f64::from(x.iter().zip(y).map(|(p, q)| p * q).sum::<f32>())).sum()
}

/// Normalised correlation of `reference[start..start + length]` against
/// `other` shifted by each lag in `-MAX_LAG..=MAX_LAG`. A positive lag means
/// `other` holds the sound later. Needs `MAX_LAG` frames either side.
fn correlate_window(reference: &[f32], other: &[f32], start: usize, length: usize) -> Vec<f64> {
    let window = &reference[start..start + length];
    let reference_energy = dot(window, window);
    let other_energy = dot(&other[start..start + length], &other[start..start + length]);
    let scale = (reference_energy * other_energy).sqrt().max(1e-30);
    (0..=2 * MAX_LAG).map(|shift| dot(window, &other[start - MAX_LAG + shift..start - MAX_LAG + shift + length]) / scale).collect()
}

fn correlate(reference: &[f32], other: &[f32]) -> Vec<f64> {
    let length = reference.len().min(other.len());
    correlate_window(reference, other, MAX_LAG, length - 2 * MAX_LAG)
}

fn median(values: &mut [f64]) -> f64 {
    values.sort_by(f64::total_cmp);
    if values.is_empty() { 0.0 } else { values[values.len() / 2] }
}

/// The mixer resamples to follow device clocks, so its delay against the
/// original stream wanders by a few frames over seconds. That blurs a
/// whole-take comparison; quarter-second segments are short enough to hold
/// still. Returns, per segment, the strength of the mixer's own copy at
/// `main` and the lag and strength of the strongest other alignment.
fn segments(reference: &[f32], other: &[f32], main: i64) -> Vec<(f64, i64, f64)> {
    const SEGMENT: usize = 12_000;
    let length = reference.len().min(other.len());
    let mut found = Vec::new();
    let mut start = MAX_LAG;
    while start + SEGMENT + MAX_LAG <= length {
        let correlation = correlate_window(reference, other, start, SEGMENT);
        let centre = main + MAX_LAG as i64;
        let own = (centre - 5..=centre + 5).filter_map(|i| correlation.get(i as usize)).fold(0.0f64, |best, &v| best.max(v.abs()));
        let rival = (0..correlation.len())
            .filter(|&i| (i as i64 - centre).abs() >= 96)
            .max_by(|&a, &b| correlation[a].abs().total_cmp(&correlation[b].abs()))
            .unwrap_or(0);
        found.push((own, rival as i64 - MAX_LAG as i64, correlation[rival].abs()));
        start += SEGMENT;
    }
    found
}

/// The strongest alignments, at least 2 ms apart, strongest first.
fn peaks(correlation: &[f64], count: usize) -> Vec<(i64, f64)> {
    let mut order: Vec<usize> = (1..correlation.len() - 1)
        .filter(|&i| correlation[i].abs() >= correlation[i - 1].abs() && correlation[i].abs() >= correlation[i + 1].abs())
        .collect();
    order.sort_by(|&a, &b| correlation[b].abs().total_cmp(&correlation[a].abs()));
    let mut chosen: Vec<usize> = Vec::new();
    for index in order {
        if chosen.iter().all(|&c| c.abs_diff(index) >= 96) {
            chosen.push(index);
            if chosen.len() == count {
                break;
            }
        }
    }
    chosen.into_iter().map(|i| (i as i64 - MAX_LAG as i64, correlation[i])).collect()
}

fn milliseconds(frames: i64) -> f64 {
    frames as f64 * 1000.0 / f64::from(RATE)
}

fn run_capture(engine: u32, seconds: f64) -> Result<(), String> {
    // SAFETY: no preconditions.
    let own = unsafe { GetCurrentProcessId() };
    let gate = Arc::new(Barrier::new(2));
    let system_gate = gate.clone();
    let system = std::thread::spawn(move || capture(own, true, seconds, &system_gate));
    let mixer = std::thread::spawn(move || capture(engine, false, seconds, &gate));
    let system = system.join().map_err(|_| "system capture panicked")?.map_err(|e| format!("system capture: {e}"))?;
    let mixer = mixer.join().map_err(|_| "mixer capture panicked")?.map_err(|e| format!("mixer capture: {e}"))?;
    for (name, take) in [("system (all but this probe)", &system), ("mixer process tree", &mixer)] {
        println!(
            "{name}: {:.2} s, {:.1} dBFS RMS, {} packets ({} silent, {} discontinuities, {} frames of gap)",
            take.samples.len() as f64 / f64::from(RATE),
            rms_db(&take.samples),
            take.packets,
            take.silent_packets,
            take.discontinuities,
            take.padded_frames
        );
    }
    // Put both takes on one clock using their first packets' timestamps.
    let (mut a, mut b) = (system.samples.as_slice(), mixer.samples.as_slice());
    if system.first_qpc != 0 && mixer.first_qpc != 0 {
        let offset = ((mixer.first_qpc as f64 - system.first_qpc as f64) * f64::from(RATE) / 1e7).round() as i64;
        println!("first packets {:.2} ms apart; aligned by timestamp", milliseconds(offset));
        if offset > 0 {
            a = &a[(offset as usize).min(a.len())..];
        } else {
            b = &b[((-offset) as usize).min(b.len())..];
        }
    } else {
        println!("no packet timestamps; only the spacing between alignments is meaningful");
    }
    let length = a.len().min(b.len());
    if length < 4 * MAX_LAG {
        return Err("too little audio captured to compare".into());
    }
    if rms_db(&b[..length]) < -90.0 {
        println!("RESULT: the mixer process tree played nothing a capture can see in this interval.");
        return Ok(());
    }
    if rms_db(&a[..length]) < -90.0 {
        println!("RESULT: the system capture was silent in this interval.");
        return Ok(());
    }
    let (system_white, mixer_white) = (whiten(&a[..length]), whiten(&b[..length]));
    let cross = correlate(&mixer_white, &system_white);
    let own_shape = correlate(&mixer_white, &mixer_white);
    let found = peaks(&cross, 5);
    println!("where the mixer's playback lines up inside the system capture (lag of system after mixer):");
    let main = found[0].0;
    for &(lag, value) in &found {
        // The mixer's own self-similarity at the same spacing: a control for
        // rhythm or reverberation in the material itself.
        let control = own_shape.get((lag - main + MAX_LAG as i64) as usize).copied().unwrap_or(0.0);
        println!("  {:>8.2} ms  correlation {value:>6.3}  (mixer against itself at this spacing: {control:>6.3})", milliseconds(lag));
    }
    let parts = segments(&mixer_white, &system_white, main);
    let mut own: Vec<f64> = parts.iter().map(|p| p.0).collect();
    let mut rival: Vec<f64> = parts.iter().map(|p| p.2).collect();
    let mut spacing: Vec<f64> = parts.iter().map(|p| milliseconds(p.1 - main)).collect();
    let series: Vec<String> = spacing.iter().map(|s| format!("{s:.2}")).collect();
    let (own, rival, typical) = (median(&mut own), median(&mut rival), median(&mut spacing));
    let agreeing = spacing.iter().filter(|&&s| (s - typical).abs() <= 3.0).count();
    println!("in {} quarter-second segments:", parts.len());
    println!("  mixer's own copy in the system capture: median correlation {own:.3}");
    println!("  strongest other alignment: median correlation {rival:.3}, median {typical:.2} ms from the mixer's copy");
    println!("  its spacing per segment (ms): {}", series.join(" "));
    println!("  segments within 3 ms of that spacing: {agreeing} of {}", parts.len());
    // The whole-take control: the mixer's playback against itself at this
    // spacing, which rules out repetition in the material.
    let control = own_shape.get(((typical * f64::from(RATE) / 1000.0).round() as i64 + MAX_LAG as i64) as usize).copied().unwrap_or(0.0).abs();
    if rival >= 0.2 && agreeing * 4 >= parts.len() * 3 && control < 0.1 {
        println!(
            "RESULT: two copies. The system capture holds the mixer's playback and the same sound about {:.1} ms {} it.",
            typical.abs(),
            if typical < 0.0 { "before" } else { "after" }
        );
    } else {
        println!("RESULT: one copy. Nothing else in the system capture lines up consistently with the mixer's playback within 250 ms.");
    }
    Ok(())
}

fn run_play(endpoint: &str, seconds: f64, level_db: f64) -> Result<(), String> {
    let apartment = Apartment::enter();
    if !apartment.ok() {
        return Err("COM could not start".into());
    }
    // SAFETY: COM initialised above.
    let enumerator: IMMDeviceEnumerator = unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }.map_err(|e| e.to_string())?;
    let id = wide(endpoint);
    // SAFETY: `id` is a NUL-terminated string that outlives the call.
    let device = unsafe { enumerator.GetDevice(PCWSTR(id.as_ptr())) }.map_err(|e| format!("endpoint not found: {e}"))?;
    // SAFETY: COM activation on a live device.
    let client: IAudioClient = unsafe { device.Activate(CLSCTX_ALL, None) }.map_err(|e| e.to_string())?;
    let format = float_stereo();
    // SAFETY: valid format for the duration of the call.
    unsafe {
        client.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            AUDCLNT_STREAMFLAGS_EVENTCALLBACK | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
            0,
            0,
            &format,
            None,
        )
    }
    .map_err(|e| format!("initialize failed: {e}"))?;
    let event = Event::new(false).map_err(|e| e.to_string())?;
    // SAFETY: COM calls on the initialised client.
    unsafe { client.SetEventHandle(event.handle()) }.map_err(|e| e.to_string())?;
    // SAFETY: as above.
    let render: IAudioRenderClient = unsafe { client.GetService() }.map_err(|e| e.to_string())?;
    // SAFETY: as above.
    let capacity = unsafe { client.GetBufferSize() }.map_err(|e| e.to_string())?;
    // Uniform noise has an RMS of amplitude / sqrt(3).
    let amplitude = (10f64.powf(level_db / 20.0) * 3f64.sqrt()).min(1.0) as f32;
    let total = (seconds * f64::from(RATE)) as u64;
    let fade = u64::from(RATE / 10);
    let (mut written, mut seed) = (0u64, 0x9E37_79B9_7F4A_7C15u64);
    // SAFETY: starting the initialised client.
    unsafe { client.Start() }.map_err(|e| e.to_string())?;
    println!("playing noise at {level_db:.0} dBFS RMS for {seconds:.0} s");
    while written < total {
        event.wait(200);
        // SAFETY: COM call on the started client.
        let padding = unsafe { client.GetCurrentPadding() }.map_err(|e| e.to_string())?;
        let frames = u64::from(capacity - padding.min(capacity)).min(total - written) as u32;
        if frames == 0 {
            continue;
        }
        // SAFETY: the buffer holds `frames` float stereo frames until released.
        let data = unsafe { render.GetBuffer(frames) }.map_err(|e| e.to_string())?.cast::<f32>();
        for i in 0..frames as usize {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            let position = written + i as u64;
            let envelope = (position.min(total - position).min(fade) as f32) / fade as f32;
            let sample = ((seed >> 40) as f32 / 8_388_608.0 - 1.0) * amplitude * envelope;
            // SAFETY: inside the buffer obtained above.
            unsafe {
                std::ptr::write_unaligned(data.add(2 * i), sample);
                std::ptr::write_unaligned(data.add(2 * i + 1), sample);
            }
        }
        // SAFETY: releasing the buffer obtained above.
        unsafe { render.ReleaseBuffer(frames, 0) }.map_err(|e| e.to_string())?;
        written += u64::from(frames);
    }
    std::thread::sleep(Duration::from_millis(300));
    // SAFETY: stopping a started client.
    unsafe {
        let _ = client.Stop();
    }
    Ok(())
}

fn option(arguments: &[String], name: &str) -> Option<String> {
    arguments.iter().position(|a| a == name).and_then(|i| arguments.get(i + 1)).cloned()
}

fn main() {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let number = |name: &str, fallback: f64| option(&arguments, name).and_then(|v| v.parse().ok()).unwrap_or(fallback);
    let result = match arguments.first().map(String::as_str) {
        Some("capture") => match option(&arguments, "--engine").and_then(|v| v.parse::<u32>().ok()) {
            Some(engine) => run_capture(engine, number("--seconds", 8.0).clamp(2.0, 30.0)),
            None => Err("capture needs --engine <process id>".into()),
        },
        Some("play") => match option(&arguments, "--endpoint") {
            Some(endpoint) => run_play(&endpoint, number("--seconds", 12.0).clamp(1.0, 60.0), number("--level-db", -40.0).clamp(-80.0, -20.0)),
            None => Err("play needs --endpoint <endpoint id>".into()),
        },
        _ => Err("usage: share_capture_probe capture --engine <pid> | play --endpoint <id>".into()),
    };
    if let Err(message) = result {
        eprintln!("{message}");
        std::process::exit(1);
    }
}
