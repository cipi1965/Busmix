//! Plugs virtual devices in with usbip-win2's `usbip.exe`. `usbip_audio::usbip_exe` does the same, but Windows shows a
//! terminal for a moment each time.

use crate::Result;
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::{Command, Output};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
/// The first version whose low-latency mode takes transfers of any size
const LOW_LATENCY_SINCE: [u32; 4] = [0, 9, 8, 1];

fn run(exe: &Path, args: &[&str]) -> Result<Output> {
    let output = Command::new(exe).args(args).creation_flags(CREATE_NO_WINDOW).output();
    let output = output.map_err(|e| format!("{}: {e}", exe.display()))?;
    if output.status.success() {
        return Ok(output);
    }
    let said = [&output.stdout, &output.stderr].map(|o| String::from_utf8_lossy(o).trim().to_owned()).concat();
    Err(format!("usbip {} failed: {said}", args.join(" ")))
}

/// In the other mode a thread of normal priority takes the sound, which is late when all cores are busy.
fn has_low_latency(version: &str) -> bool {
    let parts: Option<Vec<u32>> = version.trim().split('.').map(|part| part.parse().ok()).collect();
    parts.is_some_and(|v| v.as_slice() >= LOW_LATENCY_SINCE.as_slice())
}

/// Plugs in a device of the server on this port. Returns the port of usbip-win2 it's at.
pub fn attach(exe: &Path, server: u16, bus_id: &str) -> Result<u32> {
    let version = run(exe, &["--version"]);
    let low = version.is_ok_and(|v| has_low_latency(&String::from_utf8_lossy(&v.stdout)));
    let server = server.to_string();
    let mut args = vec!["--tcp-port", &server, "attach", "--remote", "127.0.0.1", "--bus-id", bus_id];
    args.extend(["--once", "--terse"]);
    if low {
        args.extend(["--receive-mode", "low-latency"]);
    }
    let output = run(exe, &args)?;
    let port = String::from_utf8_lossy(&output.stdout);
    port.trim().parse().map_err(|_| format!("usbip attach returned no port: {port:?}"))
}

/// Unplugs a device that was plugged in here. Other programs use usbip-win2 too, so never all of them.
pub fn detach(exe: &Path, port: u32) -> Result<()> {
    run(exe, &["detach", "--port", &port.to_string()]).map(drop)
}

#[cfg(test)]
mod tests {
    use super::has_low_latency;

    #[test]
    fn the_version_says_which_mode_works() {
        assert!(["0.9.8.1\r\n", "0.9.9", "0.10.0.0", "1.0"].into_iter().all(has_low_latency));
        assert!(!["0.9.8.0\r\n", "0.9.7.8", "", "usbip 0.9.8.1-beta"].into_iter().any(has_low_latency));
    }
}
