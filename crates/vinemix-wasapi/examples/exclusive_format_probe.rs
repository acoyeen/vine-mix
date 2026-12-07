//! Read-only diagnostic for Direct output (ISSUE-063): which exclusive-mode
//! format each active listening device would be opened with.
//!
//! It only asks Windows whether formats are supported. No stream is opened,
//! nothing plays and nothing that is playing is interrupted. Devices are
//! numbered, not named, so the output can be kept in project records.

use vinemix_wasapi::catalog::{collect_endpoints, MixFormatCache};
use vinemix_wasapi::stream::{select_exclusive_format, ExclusiveTarget};
use vinemix_wasapi::win::{wide, Apartment};
use windows::core::PCWSTR;
use windows::Win32::Media::Audio::{IAudioClient, IMMDevice, IMMDeviceEnumerator, MMDeviceEnumerator};
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_ALL};

fn main() {
    let apartment = Apartment::enter();
    assert!(apartment.ok());
    // SAFETY: COM initialised above.
    let enumerator: IMMDeviceEnumerator = unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }.expect("enumerator");
    let endpoints = collect_endpoints(&enumerator, &[], &mut MixFormatCache::new()).expect("inventory");
    let listening: Vec<_> = endpoints.iter().filter(|e| e.state == "Active" && e.is_listening()).collect();
    println!("{} active listening devices", listening.len());
    for (index, endpoint) in listening.iter().enumerate() {
        let id = wide(&endpoint.id);
        // SAFETY: valid NUL-terminated id that outlives the call.
        let device: windows::core::Result<IMMDevice> = unsafe { enumerator.GetDevice(PCWSTR(id.as_ptr())) };
        let client = device.and_then(|device| {
            // SAFETY: COM activation on a live device.
            unsafe { device.Activate::<IAudioClient>(CLSCTX_ALL, None) }
        });
        let shared = format!("shared mix {} Hz, {} channels", endpoint.rate, endpoint.channels);
        let result = match client {
            Ok(client) => match select_exclusive_format(&client, ExclusiveTarget::Listening) {
                Ok(format) => {
                    let d = format.description();
                    let kind = if d.sub_format == Some(3) || d.format_tag == 3 { "float" } else { "PCM" };
                    let valid = if d.valid_bits_per_sample != 0 { d.valid_bits_per_sample } else { d.bits_per_sample };
                    format!("direct: {} Hz, {} channels, {valid}-bit {kind} in {}-bit samples", d.samples_per_sec, d.channels, d.bits_per_sample)
                }
                Err(code) => format!("direct: refused (0x{:08x})", code.0 as u32),
            },
            Err(error) => format!("could not be opened for the query (0x{:08x})", error.code().0 as u32),
        };
        println!("device {} ({}; {shared}) -> {result}", index + 1, endpoint.transport);
    }
}
