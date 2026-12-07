//! Control protocol v1 (`control_server.cpp`): newline-delimited JSON over a
//! named pipe that only this Windows user and SYSTEM may open, rejecting
//! remote clients. One client at a time; requests are bounded to 256 KiB.
//!
//! Because there is a single pipe instance, a connected client that stops
//! talking would keep every other client out. Each connection is therefore
//! bounded in time as well as size ([`Timeouts`]): a client that sends
//! nothing, leaves a request line unfinished or does not read its response
//! is disconnected, and the next client is served. The desktop polls at
//! least once a second and transparently reconnects an idle connection, so
//! these limits are invisible to it.

use serde_json::{json, Value};
use vinemix_ipc::{command, error_code, field, interest as interest_field, part};
use vinemix_model::config::{read_revision, Configuration};
use vinemix_model::json as model_json;
use vinemix_model::limits::{MAXIMUM_CONTROL_MESSAGE_BYTES, MAXIMUM_CONTROL_RESPONSE_BYTES};

use crate::engine::{Engine, EngineError, Interest, Known};

fn error_text(error: &EngineError) -> String {
    error.to_string()
}

/// Dispatches one already-framed request.
pub fn handle(engine: &Engine, request: &Value) -> Value {
    let mut response = json!({field::PROTOCOL_VERSION: vinemix_ipc::VERSION, field::REQUEST_ID: "", field::OK: true});
    let result = (|| -> Result<(), EngineError> {
        let Some(object) = request.as_object() else {
            return Err(EngineError::Message("A control request must be a JSON object.".into()));
        };
        response[field::REQUEST_ID] = object.get(field::REQUEST_ID).cloned().unwrap_or_else(|| json!(""));
        let protocol = model_json::at(request, field::PROTOCOL_VERSION)?;
        if !model_json::is_integer(protocol) || protocol.as_i64() != Some(vinemix_ipc::VERSION) {
            return Err(EngineError::Message("Unsupported control protocol version.".into()));
        }
        let command = model_json::get_string(model_json::at(request, field::COMMAND)?)?;
        // Optional and additive: the snapshot parts this client already has.
        let known = object.get(field::KNOWN);
        let token = |part: &str| known.and_then(|k| k.get(part)).and_then(Value::as_str);
        let known = Known { configuration: token(part::CONFIGURATION), inventory: token(part::INVENTORY) };
        // Optional and additive: what this client is currently showing.
        let interest = object.get(field::INTEREST);
        let spectrum: Option<Vec<&str>> = interest
            .and_then(|i| i.get(interest_field::SPECTRUM))
            .and_then(Value::as_array)
            .map(|ids| ids.iter().filter_map(Value::as_str).collect());
        let interest = Interest {
            spectrum: spectrum.as_deref(),
            applications: interest.and_then(|i| i.get(interest_field::APPLICATIONS)).and_then(Value::as_bool),
        };
        match command.as_str() {
            command::SNAPSHOT => response[field::SNAPSHOT] = engine.snapshot_for(known, interest),
            command::CONFIGURE => {
                let configuration = Configuration::from_json(model_json::at(request, field::CONFIGURATION)?)?;
                let expected = read_revision(model_json::at(request, field::EXPECTED_REVISION)?)?;
                // Optional and additive: `false` applies without writing the
                // settings file (a control is still being dragged).
                let persist = object.get(field::PERSIST).and_then(Value::as_bool).unwrap_or(true);
                engine.configure(configuration, expected, persist)?;
                response[field::SNAPSHOT] = engine.snapshot_for(known, interest);
            }
            command::RETRY => {
                engine.retry();
                response[field::SNAPSHOT] = engine.snapshot_for(known, interest);
            }
            command::RECOVERY_RETRY | command::RESTORE_BACKUP | command::START_FRESH => {
                engine.recover(if command == command::RECOVERY_RETRY { "retry" } else { &command })?;
                response[field::SNAPSHOT] = engine.snapshot_for(known, interest);
            }
            command::SHUTDOWN => {
                // The engine stops whatever happens to the save: a client
                // that is refused only waits and then ends the process.
                // Stopping tries the save once more and logs a failure.
                if let Err(error) = engine.flush() {
                    response[field::SAVE_ERROR] = json!(error_text(&error));
                }
                response[field::MESSAGE] = json!("Audio engine stopped.");
            }
            _ => return Err(EngineError::Message("Unknown control command.".into())),
        }
        Ok(())
    })();
    if let Err(error) = result {
        response[field::OK] = json!(false);
        response[field::ERROR] = json!(error_text(&error));
        match error {
            EngineError::Conflict => response[field::ERROR_CODE] = json!(error_code::REVISION_CONFLICT),
            EngineError::SettingsWrite(_) => response[field::ERROR_CODE] = json!(error_code::SETTINGS_WRITE_FAILED),
            EngineError::Message(_) => {}
        }
    }
    response
}

/// Processes one received line. Returns the response text and whether the
/// engine should stop after writing it.
pub fn respond(engine: &Engine, line: &[u8]) -> (String, bool) {
    let line = line.strip_suffix(b"\r").unwrap_or(line);
    match model_json::parse(line) {
        Ok(request) => {
            let response = handle(engine, &request);
            let shutdown = response[field::OK] == json!(true) && request.get(field::COMMAND).and_then(Value::as_str) == Some(command::SHUTDOWN);
            (encode_response(&response, request.get(field::LENGTH_PREFIXED_RESPONSE).and_then(Value::as_bool) == Some(true)), shutdown)
        }
        Err(error) => {
            let response = json!({field::PROTOCOL_VERSION: vinemix_ipc::VERSION, field::REQUEST_ID: "", field::OK: false, field::ERROR: error.to_string()});
            (model_json::dump(&response) + "\n", false)
        }
    }
}

/// Keep normal protocol-v1 replies byte-compatible. A client that advertises
/// length framing can receive a larger full snapshot in bounded pipe writes.
fn encode_response(response: &Value, length_framing: bool) -> String {
    let mut body = model_json::dump(response);
    if body.len() > MAXIMUM_CONTROL_RESPONSE_BYTES {
        return model_json::dump(&json!({
            field::PROTOCOL_VERSION: vinemix_ipc::VERSION, field::REQUEST_ID: response.get(field::REQUEST_ID),
            field::OK: false, field::ERROR_CODE: error_code::SNAPSHOT_TOO_LARGE,
            field::ERROR: "This audio inventory exceeds the supported 16 MiB snapshot limit."
        })) + "\n";
    }
    if length_framing && body.len() > MAXIMUM_CONTROL_MESSAGE_BYTES {
        return format!("~{}\n{body}\n", body.len());
    }
    body.push('\n');
    body
}

#[cfg(test)]
mod frame_tests {
    use super::*;

    #[test]
    fn both_response_formats_enforce_the_snapshot_limit() {
        let response = json!({"ok": true, "requestId": "r", "data": "x".repeat(MAXIMUM_CONTROL_RESPONSE_BYTES)});
        for framed in [false, true] {
            let text = encode_response(&response, framed);
            let error: Value = serde_json::from_str(&text).unwrap();
            assert_eq!(error["requestId"], "r");
            assert_eq!(error["errorCode"], "snapshot_too_large");
        }
    }

    #[test]
    fn large_inventory_uses_the_negotiated_byte_count() {
        let mut configuration = vinemix_model::defaults::default_configuration();
        for i in 0..9 {
            configuration.graph.nodes.push(vinemix_model::config::GraphNode::new(&format!("app{i}"), "appInput", "Example", 0.0, 0.0));
        }
        let mut remaining = vinemix_model::limits::MAXIMUM_SETTINGS_BYTES - crate::store::settings_text(&configuration).len();
        for node in configuration.graph.nodes.iter_mut().filter(|n| n.kind == "appInput") {
            let count = remaining.min(32768);
            node.app.executable_path = "x".repeat(count);
            remaining -= count;
        }
        assert_eq!(remaining, 0);
        assert_eq!(crate::store::settings_text(&configuration).len(), vinemix_model::limits::MAXIMUM_SETTINGS_BYTES);
        vinemix_model::validate::validate_configuration(&configuration).unwrap();
        let applications: Vec<_> = (0..1000).map(|i| json!({"name":format!("Application {i}"), "executablePath":"C:/Apps/Example.exe", "processId":i})).collect();
        let response = json!({"ok":true,"requestId":"r","snapshot":{"configuration":configuration.to_json(),"applications":applications}});
        let wire = encode_response(&response, true);
        let (prefix, body) = wire.split_once('\n').unwrap();
        assert_eq!(prefix, format!("~{}", body.len() - 1));
        assert_eq!(serde_json::from_str::<Value>(body).unwrap(), response);
        assert!(!encode_response(&response, false).starts_with('~'));
    }
}

#[cfg(windows)]
pub use pipe::{run, run_on, Timeouts};

#[cfg(windows)]
mod pipe {
    use super::*;
    use std::time::{Duration, Instant};
    use vinemix_wasapi::win::Event;
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{
        CloseHandle, LocalFree, ERROR_IO_PENDING, ERROR_PIPE_CONNECTED, HANDLE, HLOCAL, INVALID_HANDLE_VALUE, WAIT_OBJECT_0,
        WAIT_TIMEOUT,
    };
    use windows::Win32::Security::Authorization::{ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1};
    use windows::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
    use windows::Win32::Storage::FileSystem::{ReadFile, WriteFile, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, PIPE_ACCESS_DUPLEX};
    use windows::Win32::System::Pipes::{
        ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT,
    };
    use windows::Win32::System::Threading::WaitForSingleObject;
    use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};

    struct Pipe(HANDLE);

    impl Drop for Pipe {
        fn drop(&mut self) {
            if !self.0.is_invalid() {
                // SAFETY: owned pipe handle.
                unsafe {
                    let _ = CloseHandle(self.0);
                }
            }
        }
    }

    /// Per-connection time limits.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct Timeouts {
        /// No bytes from a connected client between requests.
        pub idle: Duration,
        /// From the first byte of a request line to its newline.
        pub request: Duration,
        /// For the client to accept a response.
        pub response: Duration,
    }

    impl Default for Timeouts {
        fn default() -> Self {
            // The desktop's slowest polling interval is one second.
            Self { idle: Duration::from_secs(10), request: Duration::from_secs(5), response: Duration::from_secs(5) }
        }
    }

    /// Whether an overlapped call was accepted and will complete later. Read
    /// from the error the call returned: the thread's last-error value can
    /// have been replaced by the time it is looked at.
    fn is_pending(error: &windows::core::Error) -> bool {
        error.code() == ERROR_IO_PENDING.to_hresult()
    }

    /// Waits for an overlapped operation, cancelling it when the engine stops
    /// or `deadline` passes. The OVERLAPPED storage stays alive until
    /// cancellation completes.
    fn complete(pipe: HANDLE, operation: &mut OVERLAPPED, engine: &Engine, event: &Event, deadline: Option<Instant>) -> Option<u32> {
        while !engine.stopping() {
            let slice = match deadline {
                Some(deadline) => {
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        break;
                    }
                    u32::try_from(remaining.as_millis()).unwrap_or(200).clamp(1, 200)
                }
                None => 200,
            };
            // SAFETY: valid event handle.
            let wait = unsafe { WaitForSingleObject(event.handle(), slice) };
            if wait == WAIT_OBJECT_0 {
                let mut bytes = 0u32;
                // SAFETY: the operation completed on this handle.
                return unsafe { GetOverlappedResult(pipe, operation, &mut bytes, false) }.ok().map(|()| bytes);
            }
            if wait != WAIT_TIMEOUT {
                break;
            }
        }
        let mut bytes = 0u32;
        // SAFETY: cancel, then wait for the cancellation to finish.
        unsafe {
            let _ = CancelIoEx(pipe, Some(operation));
            let _ = GetOverlappedResult(pipe, operation, &mut bytes, true);
        }
        None
    }

    fn read_chunk(pipe: HANDLE, buffer: &mut [u8], engine: &Engine, event: &Event, deadline: Instant) -> Option<u32> {
        let mut operation = OVERLAPPED { hEvent: event.handle(), ..Default::default() };
        event.reset();
        let mut count = 0u32;
        // SAFETY: the buffer and OVERLAPPED outlive the operation (we wait).
        match unsafe { ReadFile(pipe, Some(buffer), Some(&mut count), Some(&mut operation)) } {
            Ok(()) => Some(count),
            Err(error) if is_pending(&error) => complete(pipe, &mut operation, engine, event, Some(deadline)),
            Err(_) => None,
        }
    }

    fn write_all(pipe: HANDLE, text: &[u8], engine: &Engine, event: &Event, deadline: Instant) -> bool {
        let mut offset = 0;
        while offset < text.len() {
            let requested = (text.len() - offset).min(32768);
            let mut operation = OVERLAPPED { hEvent: event.handle(), ..Default::default() };
            event.reset();
            let mut count = 0u32;
            // SAFETY: as in `read_chunk`.
            let written = match unsafe { WriteFile(pipe, Some(&text[offset..offset + requested]), Some(&mut count), Some(&mut operation)) }
            {
                Ok(()) => Some(count),
                Err(error) if is_pending(&error) => complete(pipe, &mut operation, engine, event, Some(deadline)),
                Err(_) => None,
            };
            match written {
                Some(count) if count > 0 => offset += count as usize,
                _ => return false,
            }
        }
        true
    }

    /// Serves control clients on the per-user pipe until the engine stops.
    pub fn run(engine: &Engine) -> Result<(), String> {
        run_on(engine, &vinemix_platform::pipe_name()?, Timeouts::default())
    }

    /// Serves control clients on `pipe_name` (tests use a private name).
    pub fn run_on(engine: &Engine, pipe_name: &str, timeouts: Timeouts) -> Result<(), String> {
        let sid = vinemix_platform::current_user_sid()?;
        // The desktop verifies the pipe owner's SID. An elevated token can
        // otherwise assign the Administrators group as the default owner.
        let sddl = vinemix_platform::wide(&format!("O:{sid}D:P(A;;GA;;;SY)(A;;GA;;;{sid})"));
        let mut descriptor = PSECURITY_DESCRIPTOR::default();
        // SAFETY: valid SDDL; the descriptor is freed below.
        unsafe { ConvertStringSecurityDescriptorToSecurityDescriptorW(PCWSTR(sddl.as_ptr()), SDDL_REVISION_1, &mut descriptor, None) }
            .map_err(|_| "Cannot secure the local control connection.".to_owned())?;
        struct FreeDescriptor(PSECURITY_DESCRIPTOR);
        impl Drop for FreeDescriptor {
            fn drop(&mut self) {
                // SAFETY: allocated by ConvertStringSecurityDescriptorToSecurityDescriptorW.
                unsafe {
                    let _ = LocalFree(Some(HLOCAL(self.0 .0)));
                }
            }
        }
        let _free = FreeDescriptor(descriptor);
        let security = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor.0,
            bInheritHandle: false.into(),
        };
        let name = vinemix_platform::wide(pipe_name);
        // SAFETY: valid name and security attributes.
        let pipe = unsafe {
            CreateNamedPipeW(
                PCWSTR(name.as_ptr()),
                PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED | FILE_FLAG_FIRST_PIPE_INSTANCE,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                1,
                65536,
                65536,
                0,
                Some(&security),
            )
        };
        if pipe == INVALID_HANDLE_VALUE {
            return Err("Cannot create the local control connection.".into());
        }
        let pipe = Pipe(pipe);
        let event = Event::new(true).map_err(|_| "Cannot create the control event.".to_owned())?;
        while !engine.stopping() {
            event.reset();
            let mut operation = OVERLAPPED { hEvent: event.handle(), ..Default::default() };
            // SAFETY: OVERLAPPED outlives the operation (we wait or cancel).
            if let Err(error) = unsafe { ConnectNamedPipe(pipe.0, Some(&mut operation)) }
                && error.code() != ERROR_PIPE_CONNECTED.to_hresult()
                && !(is_pending(&error) && complete(pipe.0, &mut operation, engine, &event, None).is_some())
            {
                if engine.stopping() { break; }
                // A client may connect and close before ConnectNamedPipe runs.
                // SAFETY: owned pipe, no pending I/O after complete returns.
                unsafe { let _ = DisconnectNamedPipe(pipe.0); }
                continue;
            }
            let mut pending: Vec<u8> = Vec::with_capacity(8192);
            let mut buffer = [0u8; 8192];
            let mut keep_reading = true;
            // When the unfinished request line in `pending` began arriving.
            let mut request_began: Option<Instant> = None;
            while !engine.stopping() && keep_reading {
                // A silent client is bounded by `idle`; a client that started
                // a line must finish it within `request` of its first byte.
                let deadline = match request_began {
                    Some(began) => began + timeouts.request,
                    None => Instant::now() + timeouts.idle,
                };
                let Some(received) = read_chunk(pipe.0, &mut buffer, engine, &event, deadline).filter(|&n| n > 0) else { break };
                let arrived = Instant::now();
                pending.extend_from_slice(&buffer[..received as usize]);
                while let Some(newline) = pending.iter().position(|&b| b == b'\n') {
                    if newline + 1 > MAXIMUM_CONTROL_MESSAGE_BYTES {
                        keep_reading = false;
                        break;
                    }
                    request_began = None;
                    let line: Vec<u8> = pending.drain(..=newline).collect();
                    let (text, shutdown) = respond(engine, &line[..line.len() - 1]);
                    if !write_all(pipe.0, text.as_bytes(), engine, &event, Instant::now() + timeouts.response) {
                        keep_reading = false;
                        break;
                    }
                    if shutdown {
                        engine.request_stop();
                        keep_reading = false;
                        break;
                    }
                }
                if pending.len() >= MAXIMUM_CONTROL_MESSAGE_BYTES { break; }
                if !pending.is_empty() { request_began.get_or_insert(arrived); }
            }
            // SAFETY: cancel outstanding I/O and disconnect the client.
            unsafe {
                let _ = CancelIoEx(pipe.0, None);
                let _ = DisconnectNamedPipe(pipe.0);
            }
            // A client that left in the middle of a drag never sent the
            // configure that saves it.
            engine.flush_logged();
        }
        Ok(())
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use windows::Win32::Foundation::{SetLastError, ERROR_BROKEN_PIPE, ERROR_SUCCESS};

        /// AUD-16: the answer comes from the returned error, whatever the
        /// thread's last-error value has become since.
        #[test]
        fn a_pending_operation_is_recognised_from_the_returned_error() {
            let pending = windows::core::Error::from_hresult(ERROR_IO_PENDING.to_hresult());
            let broken = windows::core::Error::from_hresult(ERROR_BROKEN_PIPE.to_hresult());
            for last in [ERROR_SUCCESS, ERROR_IO_PENDING] {
                // SAFETY: sets this thread's last-error value only.
                unsafe { SetLastError(last) };
                assert!(is_pending(&pending));
                assert!(!is_pending(&broken));
            }
        }
    }
}
