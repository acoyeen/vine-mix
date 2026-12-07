//! Device identity and stream-selection policy, shared by enumeration,
//! workers and validation (`windows_audio.cpp`, `engine.cpp`). Platform-free.

use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use vinemix_model::config::DeviceBinding;
use vinemix_model::status::Endpoint;

/// Whether a device description names a known virtual/routing driver.
pub fn virtual_name(description: &str) -> bool {
    let lower = description.to_ascii_lowercase();
    const MARKERS: [&str; 12] = [
        "virtual",
        "voicemeeter",
        "vb-audio",
        "vbaudio",
        "vb cable",
        "vb-cable",
        "cable input",
        "cable output",
        "motiv mix",
        "motive mix",
        "steelseries sonar",
        "wave link",
    ];
    MARKERS.iter().any(|marker| lower.contains(marker))
}

/// The routing-cable family named by a driver/interface description. A
/// user-facing endpoint name alone never identifies a cable family.
pub fn transport_family(device_description: &str, is_virtual: bool) -> &'static str {
    let compact: String = device_description
        .bytes()
        .filter(u8::is_ascii_alphanumeric)
        .map(|b| char::from(b.to_ascii_lowercase()))
        .collect();
    if compact.contains("voicemeeter") {
        return "otherVirtual";
    }
    if compact.contains("vbaudiovirtualcable") || compact.contains("vbcable") || compact.contains("vbaudiocable") {
        return "vbCable";
    }
    if compact.contains("virtualaudiocable") {
        return "vacLite";
    }
    if is_virtual { "otherVirtual" } else { "physical" }
}

/// `DEVICE_STATE_*` bits to the wire spelling.
pub fn endpoint_state(state: u32) -> &'static str {
    const ACTIVE: u32 = 0x1;
    const DISABLED: u32 = 0x2;
    const UNPLUGGED: u32 = 0x8;
    if state & ACTIVE != 0 {
        "Active"
    } else if state & DISABLED != 0 {
        "Disabled"
    } else if state & UNPLUGGED != 0 {
        "Unplugged"
    } else {
        "Missing"
    }
}

/// Worker resolution ([`vinemix_model::identity`]): the active endpoint the
/// binding provably means, else the (inactive) exact match for diagnostics.
/// Names never select, and an ambiguous identity resolves to nothing.
pub fn resolve_endpoint(devices: &[Endpoint], selection: &DeviceBinding, capture: bool) -> Option<Endpoint> {
    use vinemix_model::identity::{exact, resolve, Resolution};
    let direction = if capture { "capture" } else { "render" };
    match resolve(devices, selection, direction) {
        Resolution::Active(endpoint, _) => Some(endpoint.clone()),
        Resolution::Ambiguous => None, // Never guess between ambiguous identities.
        Resolution::Unresolved => exact(devices, selection, direction).cloned(),
    }
}

/// A Listening output with Direct on: the same devices as `"listening"`,
/// opened in exclusive mode.
pub const LISTENING_DIRECT: &str = "listeningDirect";

/// Both spellings of a Listening output's transport.
pub fn is_listening_transport(required_transport: &str) -> bool {
    required_transport == "listening" || required_transport == LISTENING_DIRECT
}

/// Why `endpoint` cannot back this stream, or `None` when it can.
pub fn stream_endpoint_rejection(
    endpoint: &Endpoint,
    capture: bool,
    microphone: bool,
    required_transport: &str,
) -> Option<&'static str> {
    if endpoint.direction != if capture { "capture" } else { "render" } {
        return Some("The device has the wrong audio direction for this node");
    }
    if is_listening_transport(required_transport) {
        return if !capture && endpoint.is_listening() {
            None
        } else {
            Some("Choose a listening device here; use Virtual output for VAC")
        };
    }
    if !required_transport.is_empty() && endpoint.transport != required_transport {
        return Some(match required_transport {
            "physical" => "Select a physical device in this slot",
            "vbCable" => "Select the VB-CABLE receive endpoint in setup",
            "vacLite" => "Select the VAC Lite send endpoint in setup",
            _ => "Device does not match the required audio transport",
        });
    }
    if capture && !microphone && !endpoint.is_virtual {
        return Some("Select the virtual cable receive endpoint in setup");
    }
    None
}

/// Whether an endpoint's mix format (channels, rate) differs from the one a
/// stream was opened against. The inventory holds zeros for an endpoint
/// whose format it has not managed to read yet: that is no format at all,
/// and reading it later is not a change.
pub fn format_changed(opened: (u32, u32), now: (u32, u32)) -> bool {
    let known = |format: (u32, u32)| format.0 != 0 && format.1 != 0;
    known(opened) && known(now) && opened != now
}

/// Whether an open stream is still the right stream for `selection` in this
/// inventory: the binding still resolves to the same active endpoint with
/// the same mix format, and that endpoint is still acceptable for the slot.
/// Evaluated by the catalog thread for every open stream when the inventory
/// changes, so a stream thread never resolves bindings itself.
#[allow(clippy::too_many_arguments)]
pub fn stream_still_selected(
    devices: &[Endpoint],
    selection: &DeviceBinding,
    capture: bool,
    microphone: bool,
    required_transport: &str,
    endpoint_id: &str,
    channels: u32,
    rate: u32,
) -> bool {
    match resolve_endpoint(devices, selection, capture) {
        Some(selected) => {
            selected.state == "Active"
                && selected.id == endpoint_id
                && !format_changed((channels, rate), (selected.channels, selected.rate))
                && stream_endpoint_rejection(&selected, capture, microphone, required_transport).is_none()
        }
        None => false,
    }
}

/// Forgiveness for glitches around device-inventory changes, bounded so that
/// a continuous run of changes cannot exempt a stream indefinitely.
///
/// Each inventory change opens a [`TopologyGrace::SETTLE_SECONDS`] window in
/// which glitches are attributed to Windows rebuilding its audio graph. A
/// run of changes (each within [`TopologyGrace::QUIET_SECONDS`] of the last)
/// shares one allowance of [`TopologyGrace::MAXIMUM_SECONDS`] from its first
/// change; after that the stream is judged normally until the inventory has
/// been quiet for `QUIET_SECONDS`. Times are seconds on any monotonic clock.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct TopologyGrace {
    run_started: Option<f64>,
    last_change: Option<f64>,
}

impl TopologyGrace {
    pub const SETTLE_SECONDS: f64 = 5.0;
    pub const MAXIMUM_SECONDS: f64 = 15.0;
    pub const QUIET_SECONDS: f64 = 30.0;

    /// Records an inventory change at `now`. Returns whether it grants grace
    /// (recent glitches may be forgiven and the settle window applies).
    pub fn changed(&mut self, now: f64) -> bool {
        let continues = self.last_change.is_some_and(|last| now - last < Self::QUIET_SECONDS);
        if !continues {
            self.run_started = Some(now);
        }
        self.last_change = Some(now);
        self.run_started.is_some_and(|start| now - start < Self::MAXIMUM_SECONDS)
    }

    /// Whether glitches at `now` are still attributed to a recent change.
    pub fn settling(&self, now: f64) -> bool {
        match (self.run_started, self.last_change) {
            (Some(start), Some(last)) => now - last < Self::SETTLE_SECONDS && now - start < Self::MAXIMUM_SECONDS,
            _ => false,
        }
    }
}

/// Which of this engine's render streams hold which endpoint, and whether
/// exclusively.
///
/// Windows refuses a shared stream on a device that another stream holds
/// exclusively, and an exclusive stream on a device with any stream open.
/// When an output changes mode, the worker for the new mode is created while
/// the old worker is still playing. It waits here for the old one to let go
/// instead of failing to open and backing off.
#[derive(Debug, Default)]
pub struct EndpointClaims {
    table: Mutex<ClaimTable>,
    released: Condvar,
}

#[derive(Debug, Default)]
struct ClaimTable {
    last_token: u64,
    /// (token, endpoint ID, exclusive)
    held: Vec<(u64, String, bool)>,
}

/// One stream's hold on an endpoint. Dropping it wakes the workers waiting
/// for that endpoint.
#[derive(Debug)]
pub struct EndpointClaim {
    claims: Arc<EndpointClaims>,
    token: u64,
    waited: bool,
}

impl EndpointClaims {
    /// Records a hold on `endpoint` once no other stream holds it in a
    /// conflicting mode. Waits at most `limit` for that, then records the
    /// hold anyway and lets the device decide. Returns `None` as soon as
    /// `cancelled` reports true.
    pub fn acquire(self: &Arc<Self>, endpoint: &str, exclusive: bool, limit: Duration, cancelled: &dyn Fn() -> bool) -> Option<EndpointClaim> {
        // Nothing signals this wait when `cancelled` turns true, so it is
        // looked at again this often. A release ends the wait at once.
        const CANCEL_CHECK: Duration = Duration::from_millis(20);
        let deadline = Instant::now() + limit;
        let mut waited = false;
        let mut table = self.table.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        loop {
            if cancelled() {
                return None;
            }
            let conflict = table.held.iter().any(|(_, held, held_exclusive)| held == endpoint && (exclusive || *held_exclusive));
            let remaining = deadline.saturating_duration_since(Instant::now());
            if !conflict || remaining.is_zero() {
                break;
            }
            waited = true;
            table = self.released.wait_timeout(table, remaining.min(CANCEL_CHECK)).unwrap_or_else(std::sync::PoisonError::into_inner).0;
        }
        table.last_token += 1;
        let token = table.last_token;
        table.held.push((token, endpoint.to_owned(), exclusive));
        Some(EndpointClaim { claims: Arc::clone(self), token, waited })
    }
}

impl EndpointClaim {
    /// Whether another stream had to let go of the endpoint first.
    pub fn waited(&self) -> bool {
        self.waited
    }
}

impl Drop for EndpointClaim {
    fn drop(&mut self) {
        self.claims.table.lock().unwrap_or_else(std::sync::PoisonError::into_inner).held.retain(|(token, ..)| *token != self.token);
        self.claims.released.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn endpoint(id: &str, stable: &str, direction: &str, state: &str) -> Endpoint {
        Endpoint {
            id: id.into(),
            stable_id: stable.into(),
            direction: direction.into(),
            state: state.into(),
            transport: "physical".into(),
            ..Endpoint::default()
        }
    }

    #[test]
    fn exact_active_id_wins_then_unique_stable_id() {
        let devices = vec![
            endpoint("a", "s", "capture", "Unplugged"),
            endpoint("b", "s", "capture", "Active"),
            endpoint("c", "t", "capture", "Active"),
            endpoint("d", "t", "capture", "Active"),
        ];
        let bind = |id: &str, stable: &str| DeviceBinding { id: id.into(), stable_id: stable.into(), ..DeviceBinding::default() };
        assert_eq!(resolve_endpoint(&devices, &bind("a", "s"), true).unwrap().id, "b");
        assert!(resolve_endpoint(&devices, &bind("", "t"), true).is_none(), "ambiguous stable identity");
        assert_eq!(resolve_endpoint(&devices, &bind("a", "zz"), true).unwrap().id, "a", "diagnosable exact match");
        assert!(resolve_endpoint(&devices, &bind("a", "s"), false).is_none(), "direction matters");
    }

    /// RUST-REV-015: a storm of inventory changes cannot renew the settle
    /// window forever, and ordinary isolated changes keep their full grace.
    #[test]
    fn topology_grace_is_bounded_across_a_storm() {
        let mut grace = TopologyGrace::default();
        assert!(!grace.settling(0.0));
        // An isolated change: the full settle window, then normal judgement.
        assert!(grace.changed(100.0));
        assert!(grace.settling(100.0) && grace.settling(104.9));
        assert!(!grace.settling(105.0));
        // A storm: a change every second for two minutes.
        let mut grace = TopologyGrace::default();
        let mut granted = 0;
        let mut settled_seconds = 0;
        for second in 0..120 {
            let now = 1000.0 + f64::from(second);
            if grace.changed(now) {
                granted += 1;
            }
            if grace.settling(now + 0.5) {
                settled_seconds += 1;
            }
        }
        assert_eq!(granted, 15, "grace is granted only inside the storm's first 15 s");
        assert_eq!(settled_seconds, 15, "a real underrun after that reaches the stability fallback");
        // The storm ends; after 30 quiet seconds a new change has full grace.
        assert!(!grace.settling(1125.0));
        assert!(!grace.changed(1140.0), "21 s after the last change is still the same run");
        assert!(grace.changed(1171.0), "a change after 30 quiet seconds starts a new allowance");
        assert!(grace.settling(1175.9));
        assert!(!grace.settling(1176.0));
    }

    #[test]
    fn open_stream_validity_follows_identity_format_and_slot() {
        let mut active = endpoint("a", "s", "capture", "Active");
        active.channels = 2;
        active.rate = 48_000;
        let other = endpoint("z", "t", "render", "Active");
        let bind = DeviceBinding { id: "a".into(), stable_id: "s".into(), ..DeviceBinding::default() };
        let valid = |devices: &[Endpoint]| stream_still_selected(devices, &bind, true, true, "", "a", 2, 48_000);
        assert!(valid(&[active.clone(), other.clone()]));
        // Unrelated endpoints coming, going or changing do not end the stream.
        assert!(valid(&[active.clone()]));
        let mut renamed = other.clone();
        renamed.name = "Renamed example".into();
        renamed.rate = 44_100;
        assert!(valid(&[active.clone(), renamed, endpoint("new", "", "capture", "Active")]));
        // This endpoint's format, state or identity changing does.
        let mut reformatted = active.clone();
        reformatted.rate = 44_100;
        assert!(!valid(&[reformatted]));
        let mut unplugged = active.clone();
        unplugged.state = "Unplugged".into();
        assert!(!valid(&[unplugged.clone()]));
        assert!(!valid(&[]));
        // A replacement with the same stable identity is a different stream.
        let mut replacement = endpoint("b", "s", "capture", "Active");
        replacement.channels = 2;
        replacement.rate = 48_000;
        assert!(!valid(&[unplugged, replacement]));
    }

    /// AUD-13: an endpoint whose first format probe failed is listed with
    /// zeros. Filling them in later is not a format change, so a stream
    /// opened in between is not made to reopen.
    #[test]
    fn an_unread_mix_format_is_not_a_format_change() {
        assert!(!format_changed((0, 0), (2, 48_000)));
        assert!(!format_changed((2, 48_000), (0, 0)));
        assert!(!format_changed((2, 48_000), (2, 48_000)));
        assert!(format_changed((2, 48_000), (2, 44_100)));
        assert!(format_changed((2, 48_000), (6, 48_000)));
        let mut active = endpoint("a", "s", "capture", "Active");
        active.channels = 2;
        active.rate = 48_000;
        let bind = DeviceBinding { id: "a".into(), stable_id: "s".into(), ..DeviceBinding::default() };
        assert!(stream_still_selected(&[active], &bind, true, true, "", "a", 0, 0));
    }

    #[test]
    fn transport_families() {
        assert_eq!(transport_family("VB-Audio Virtual Cable", true), "vbCable");
        assert_eq!(transport_family("Virtual Audio Cable", true), "vacLite");
        assert_eq!(transport_family("VoiceMeeter Input", true), "otherVirtual");
        assert_eq!(transport_family("Realtek(R) Audio", false), "physical");
        assert!(virtual_name("CABLE Output (VB-Audio Virtual Cable)"));
        assert!(!virtual_name("Headset Microphone"));
    }

    /// AUD-02: Direct on, then off. The stream for the new mode waits for
    /// the old stream to let go, then goes ahead at once: it never has to
    /// fail to open and sit out a retry delay (the shortest is 250 ms).
    #[test]
    fn a_mode_change_waits_for_the_old_stream_to_release_the_endpoint() {
        let claims = Arc::new(EndpointClaims::default());
        for (old_exclusive, new_exclusive) in [(false, true), (true, false)] {
            let old = claims.acquire("{phones}", old_exclusive, Duration::from_secs(10), &|| false).unwrap();
            assert!(!old.waited());
            let registry = Arc::clone(&claims);
            let new = std::thread::spawn(move || {
                let claim = registry.acquire("{phones}", new_exclusive, Duration::from_secs(10), &|| false).unwrap();
                (Instant::now(), claim)
            });
            std::thread::sleep(Duration::from_millis(120));
            assert!(!new.is_finished(), "the device is still held in the other mode");
            let released = Instant::now();
            drop(old);
            let (acquired, claim) = new.join().unwrap();
            assert!(claim.waited());
            assert!(acquired.saturating_duration_since(released) < Duration::from_millis(200), "woken by the release, not by a retry delay");
        }
        assert!(claims.table.lock().unwrap().held.is_empty());
    }

    #[test]
    fn streams_that_can_coexist_do_not_wait() {
        let claims = Arc::new(EndpointClaims::default());
        let limit = Duration::from_secs(10);
        let started = Instant::now();
        let shared = claims.acquire("{speakers}", false, limit, &|| false).unwrap();
        let also_shared = claims.acquire("{speakers}", false, limit, &|| false).unwrap();
        let other_device = claims.acquire("{phones}", true, limit, &|| false).unwrap();
        assert!(!shared.waited() && !also_shared.waited() && !other_device.waited());
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn a_waiting_stream_stops_waiting_when_cancelled_or_out_of_time() {
        let claims = Arc::new(EndpointClaims::default());
        let _held = claims.acquire("{phones}", true, Duration::ZERO, &|| false).unwrap();
        // Stopped or reassigned while waiting: no claim, and promptly.
        let started = Instant::now();
        let cancel_at = started + Duration::from_millis(60);
        assert!(claims.acquire("{phones}", false, Duration::from_secs(10), &|| Instant::now() >= cancel_at).is_none());
        assert!(started.elapsed() < Duration::from_secs(5));
        // The wait is bounded; after it the device itself decides.
        let started = Instant::now();
        let late = claims.acquire("{phones}", false, Duration::from_millis(80), &|| false).unwrap();
        assert!(late.waited());
        assert!(started.elapsed() >= Duration::from_millis(80));
    }

    #[test]
    fn rejections_explain_the_slot() {
        let mut vac = endpoint("v", "", "render", "Active");
        vac.transport = "vacLite".into();
        assert_eq!(
            stream_endpoint_rejection(&vac, false, false, "listening"),
            Some("Choose a listening device here; use Virtual output for VAC")
        );
        assert_eq!(stream_endpoint_rejection(&vac, false, false, "vacLite"), None);
        // Direct changes how a Listening output opens, not which devices it accepts.
        let speakers = endpoint("s", "", "render", "Active");
        for transport in ["listening", LISTENING_DIRECT] {
            assert_eq!(stream_endpoint_rejection(&speakers, false, false, transport), None);
            assert!(stream_endpoint_rejection(&vac, false, false, transport).is_some());
        }
        let mic = endpoint("m", "", "capture", "Active");
        assert_eq!(stream_endpoint_rejection(&mic, true, true, ""), None);
        assert_eq!(
            stream_endpoint_rejection(&mic, true, false, "vbCable"),
            Some("Select the VB-CABLE receive endpoint in setup")
        );
    }
}
