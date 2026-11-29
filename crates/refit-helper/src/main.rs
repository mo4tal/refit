// SPDX-License-Identifier: GPL-3.0-or-later
// `refit-helper` — Minimal, zero-GTK root Polkit broker with kernel SO_PEERCRED & strict allowlist.

use refit_core::preflight::detect_active_locks;
use refit_core::protocol::{BrokerRequest, BrokerResponse, SystemAction};
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::process::{Command, Stdio};

fn peer_credentials(stream: &UnixStream) -> std::io::Result<(u32, u32)> {
    let mut cred = libc::ucred {
        pid: 0,
        uid: u32::MAX,
        gid: u32::MAX,
    };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    let rc = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&mut cred as *mut libc::ucred).cast(),
            &mut len,
        )
    };
    if rc != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok((cred.uid, cred.pid as u32))
}

fn send_resp(stream: &mut UnixStream, resp: &BrokerResponse) -> std::io::Result<()> {
    let line = serde_json::to_string(resp).map_err(std::io::Error::other)?;
    writeln!(stream, "{line}")?;
    stream.flush()
}

fn run_allowlisted(action: SystemAction, stream: &mut UnixStream) -> std::io::Result<i32> {
    let argv = action.fixed_argv();
    let mut child = Command::new(argv[0])
        .args(&argv[1..])
        .env_clear()
        .env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin")
        .env("LC_ALL", "C")
        .env("DEBIAN_FRONTEND", "noninteractive")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;

    if let Some(mut stdout) = child.stdout.take() {
        let mut buf = [0u8; 4096];
        loop {
            let n = stdout.read(&mut buf)?;
            if n == 0 {
                break;
            }
            let chunk = String::from_utf8_lossy(&buf[..n]).into_owned();
            send_resp(
                stream,
                &BrokerResponse::Chunk {
                    stream: "stdout".into(),
                    data: chunk,
                },
            )?;
        }
    }

    let status = child.wait()?;
    Ok(status.code().unwrap_or(1))
}

fn handle_client(mut stream: UnixStream, allowed_uid: u32) -> std::io::Result<bool> {
    let (peer_uid, peer_pid) = peer_credentials(&stream)?;
    if peer_uid != allowed_uid {
        let _ = send_resp(
            &mut stream,
            &BrokerResponse::Error {
                message: format!("Unauthorized peer UID {peer_uid} (expected {allowed_uid})"),
            },
        );
        return Ok(false);
    }

    let mut reader = BufReader::new(stream.try_clone()?);
    let mut line = String::new();
    while reader.read_line(&mut line)? > 0 {
        let req: Result<BrokerRequest, _> = serde_json::from_str(line.trim());
        line.clear();

        match req {
            Ok(BrokerRequest::Ping) => {
                send_resp(&mut stream, &BrokerResponse::Pong { uid: peer_uid, pid: peer_pid })?;
            }
            Ok(BrokerRequest::Preflight) => {
                send_resp(&mut stream, &BrokerResponse::PreflightOk { locks: detect_active_locks() })?;
            }
            Ok(BrokerRequest::Apply { action }) => {
                let locks = detect_active_locks();
                if !locks.is_empty() {
                    send_resp(
                        &mut stream,
                        &BrokerResponse::Error {
                            message: format!("Refusing to run while lock active: {}", locks.join(", ")),
                        },
                    )?;
                } else {
                    match run_allowlisted(action, &mut stream) {
                        Ok(code) => send_resp(&mut stream, &BrokerResponse::Done { exit_code: code })?,
                        Err(e) => send_resp(&mut stream, &BrokerResponse::Error { message: e.to_string() })?,
                    }
                }
            }
            Ok(BrokerRequest::Close) => {
                send_resp(&mut stream, &BrokerResponse::Closed)?;
                return Ok(true);
            }
            Err(e) => {
                send_resp(&mut stream, &BrokerResponse::Error { message: format!("Invalid request: {e}") })?;
            }
        }
    }
    Ok(false)
}

fn self_test() -> Result<(), Box<dyn std::error::Error>> {
    let uid = unsafe { libc::geteuid() };
    let tmp = std::env::temp_dir().join(format!("refit-helper-selftest-{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    fs::DirBuilder::new().recursive(true).mode(0o700).create(&tmp)?;
    let sock_path = tmp.join("broker.sock");
    let listener = UnixListener::bind(&sock_path)?;
    fs::set_permissions(&sock_path, fs::Permissions::from_mode(0o600))?;

    // 1. Authorized UID Ping + Preflight + Close
    let sock_c = sock_path.clone();
    let srv = std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let _ = handle_client(stream, uid);
        // 2. Unauthorized UID test (expect rejection)
        let (stream2, _) = listener.accept().unwrap();
        let _ = handle_client(stream2, uid.wrapping_add(1));
    });

    let mut client = UnixStream::connect(&sock_c)?;
    writeln!(client, "{}", serde_json::to_string(&BrokerRequest::Ping)?)?;
    writeln!(client, "{}", serde_json::to_string(&BrokerRequest::Preflight)?)?;
    writeln!(client, "{}", serde_json::to_string(&BrokerRequest::Close)?)?;
    client.flush()?;

    let mut rdr = BufReader::new(client);
    let mut lines = Vec::new();
    for _ in 0..3 {
        let mut s = String::new();
        rdr.read_line(&mut s)?;
        lines.push(s);
    }
    assert!(lines[0].contains("\"pong\""));
    assert!(lines[1].contains("\"preflight_ok\""));
    assert!(lines[2].contains("\"closed\""));

    let mut bad_client = UnixStream::connect(&sock_c)?;
    writeln!(bad_client, "{}", serde_json::to_string(&BrokerRequest::Ping)?)?;
    let mut bad_resp = String::new();
    BufReader::new(bad_client).read_line(&mut bad_resp)?;
    assert!(bad_resp.contains("Unauthorized peer UID"));

    srv.join().unwrap();
    let _ = fs::remove_dir_all(&tmp);
    println!("refit-helper self-test: PASSED (SO_PEERCRED, 0600 socket, Ping/Preflight/Close, wrong-UID reject)");
    Ok(())
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().collect();
    if args.len() == 2 && args[1] == "--self-test" {
        return self_test();
    }
    if args.len() != 2 || args[1] != "--serve" {
        eprintln!("refit-helper: only fixed `--serve` or `--self-test` is permitted");
        std::process::exit(2);
    }

    let euid = unsafe { libc::geteuid() };
    if euid != 0 {
        eprintln!("refit-helper --serve requires root via Polkit");
        std::process::exit(1);
    }
    let allowed_uid: u32 = std::env::var("PKEXEC_UID")
        .ok()
        .and_then(|v| v.parse().ok())
        .filter(|&u| u != 0)
        .ok_or("Missing valid non-root PKEXEC_UID")?;

    let dir = PathBuf::from(format!("/run/refit-helper-{}", std::process::id()));
    fs::DirBuilder::new().recursive(true).mode(0o700).create(&dir)?;
    let sock_path = dir.join("broker.sock");
    let listener = UnixListener::bind(&sock_path)?;
    fs::set_permissions(&sock_path, fs::Permissions::from_mode(0o600))?;

    println!("SOCKET={}", sock_path.display());

    for incoming in listener.incoming() {
        match incoming {
            Ok(stream) => {
                if handle_client(stream, allowed_uid).unwrap_or(false) {
                    break;
                }
            }
            Err(_) => break,
        }
    }

    let _ = fs::remove_dir_all(&dir);
    Ok(())
}
