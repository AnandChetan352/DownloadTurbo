//! DownloadTurbo native messaging host.
//!
//! Chrome/Firefox spawn this binary as a stdio subprocess. Browser messages
//! use native-messaging framing: a 4-byte little-endian length followed by a
//! UTF-8 JSON payload. This host forwards each JSON payload as a line to the
//! running DownloadTurbo app over loopback TCP (127.0.0.1:47831) and frames the
//! app's JSON-line response back to the browser.

use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::time::Duration;

const APP_ADDR: &str = "127.0.0.1:47831";

fn read_frame(input: &mut impl Read) -> io::Result<Option<Vec<u8>>> {
    let mut len_buf = [0u8; 4];
    match input.read_exact(&mut len_buf) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e),
    }
    let len = u32::from_le_bytes(len_buf) as usize;
    if len > 64 * 1024 * 1024 {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "message too large"));
    }
    let mut buf = vec![0u8; len];
    input.read_exact(&mut buf)?;
    Ok(Some(buf))
}

fn write_frame(output: &mut impl Write, payload: &[u8]) -> io::Result<()> {
    output.write_all(&(payload.len() as u32).to_le_bytes())?;
    output.write_all(payload)?;
    output.flush()
}

fn app_error(msg: &str) -> Vec<u8> {
    serde_json::json!({"ok": false, "error": msg}).to_string().into_bytes()
}

fn forward(payload: &[u8]) -> Vec<u8> {
    // Payload should be a JSON object; append newline for the app's line protocol.
    let mut line = payload.to_vec();
    if !line.ends_with(b"\n") {
        line.push(b'\n');
    }

    let result = TcpStream::connect_timeout(
        &APP_ADDR.parse().unwrap(),
        Duration::from_secs(3),
    )
    .and_then(|mut s| {
        s.set_read_timeout(Some(Duration::from_secs(30)))?;
        s.write_all(&line)?;
        let mut resp = Vec::new();
        // Read one line.
        let mut byte = [0u8; 1];
        loop {
            match s.read(&mut byte) {
                Ok(0) => break,
                Ok(_) => {
                    if byte[0] == b'\n' {
                        break;
                    }
                    resp.push(byte[0]);
                    if resp.len() > 16 * 1024 * 1024 {
                        break;
                    }
                }
                Err(e) => return Err(e),
            }
        }
        Ok(resp)
    });

    match result {
        Ok(resp) if !resp.is_empty() => resp,
        Ok(_) => app_error("empty response from DownloadTurbo app"),
        Err(e) => app_error(&format!(
            "DownloadTurbo app is not running or unreachable at {APP_ADDR}: {e}"
        )),
    }
}

fn main() {
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut input = stdin.lock();
    let mut output = stdout.lock();

    // Chrome keeps the host alive for the browser session; loop until EOF.
    while let Ok(Some(frame)) = read_frame(&mut input) {
        let response = forward(&frame);
        if write_frame(&mut output, &response).is_err() {
            break;
        }
    }
}
