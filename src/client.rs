use std::{
    env,
    io::{IsTerminal, Read, Write},
    sync::{Arc, Mutex},
    thread,
    time::Duration,
};

use anyhow::{Context, Result, anyhow, bail};
use clap::Parser;
use interprocess::{
    TryClone,
    local_socket::{GenericNamespaced, ListenerOptions, Stream, prelude::*},
};

use crate::{
    launcher::start_in_desktop_session,
    protocol::{
        Frame, IoMode, Nonce, RunConfig, nonce_to_hex, random_nonce, read_frame, write_frame,
    },
    terminal::{RawModeGuard, current_terminal_size},
};

#[derive(Debug, Parser)]
#[command(
    name = "deskpty",
    about = "Run a command in the logged-in Windows desktop session"
)]
pub struct Cli {
    /// Run the task as this user (DOMAIN\\user). Required when deskpty is started from a service account.
    #[arg(long)]
    pub user: Option<String>,

    /// Working directory for the command.
    #[arg(long)]
    pub cwd: Option<String>,

    /// Use ConPTY for terminal I/O (default).
    #[arg(long, conflicts_with = "stdio")]
    pub pty: bool,

    /// Use piped stdin/stdout/stderr instead of a PTY.
    #[arg(long, conflicts_with = "pty")]
    pub stdio: bool,

    /// Command and arguments (after optional `--`).
    #[arg(allow_hyphen_values = true, num_args = 1..)]
    pub command: Vec<String>,
}

impl Cli {
    pub fn io_mode(&self) -> IoMode {
        if self.stdio {
            IoMode::Stdio
        } else {
            IoMode::Pty
        }
    }
}

pub fn run() -> Result<()> {
    let cli = Cli::parse();
    if cli.command.is_empty() {
        bail!("usage: deskpty [--cwd DIR] [--pty | --stdio] -- COMMAND [ARGS...]");
    }

    let io_mode = cli.io_mode();
    let cwd = cli
        .cwd
        .unwrap_or_else(|| env::current_dir().unwrap().to_string_lossy().into_owned());
    let command_args = cli.command;

    let exe = helper_exe_path().context("resolve helper exe")?;
    let socket_id = random_nonce().context("generate socket nonce")?;
    let handshake_nonce = random_nonce().context("generate handshake nonce")?;
    let socket_name = format!(
        "deskpty-{}-{}",
        std::process::id(),
        nonce_to_hex(&socket_id)
    );
    let name = socket_name.clone().to_ns_name::<GenericNamespaced>()?;
    let listener = ListenerOptions::new()
        .name(name)
        .create_sync()
        .context("create local socket listener")?;

    let task = start_in_desktop_session(
        &exe,
        &socket_name,
        &nonce_to_hex(&handshake_nonce),
        cli.user.as_deref(),
    )?;
    let mut stream = accept_helper(listener, handshake_nonce).context("accept desktop helper")?;
    drop(task);

    let (cols, rows) = current_terminal_size();
    write_frame(
        &mut stream,
        &Frame::Config(RunConfig {
            cwd,
            command: command_args[0].clone(),
            args: command_args[1..].to_vec(),
            cols,
            rows,
            io_mode,
        }),
    )?;

    if io_mode == IoMode::Pty
        && (!std::io::stdin().is_terminal() || !std::io::stdout().is_terminal())
    {
        write_frame(&mut stream, &Frame::Stdin(b"\x1b[1;1R".to_vec()))?;
    }

    let writer = Arc::new(Mutex::new(stream.try_clone()?));
    {
        let writer = Arc::clone(&writer);
        ctrlc::set_handler(move || {
            if let Ok(mut stream) = writer.lock() {
                let frame = match io_mode {
                    IoMode::Pty => Frame::Stdin(vec![0x03]),
                    IoMode::Stdio => Frame::Terminate,
                };
                let _ = write_frame(&mut *stream, &frame);
            }
        })
        .context("install ctrl-c handler")?;
    }

    spawn_input_thread(Arc::clone(&writer));

    let raw_mode = if io_mode == IoMode::Pty {
        Some(RawModeGuard::enable())
    } else {
        None
    };

    if io_mode == IoMode::Pty {
        spawn_resize_thread(Arc::clone(&writer));
    }

    let mut exit_code = 1_u32;
    while let Some(frame) = read_frame(&mut stream)? {
        match frame {
            Frame::Output(payload) => {
                std::io::stdout().write_all(&payload)?;
                std::io::stdout().flush()?;
            }
            Frame::Stderr(payload) => {
                std::io::stderr().write_all(&payload)?;
                std::io::stderr().flush()?;
            }
            Frame::Exit(code) => {
                exit_code = code;
                break;
            }
            _ => {}
        }
    }

    drop(raw_mode);
    std::process::exit(exit_code as i32);
}

fn helper_exe_path() -> Result<std::path::PathBuf> {
    let path = env::current_exe()?
        .parent()
        .ok_or_else(|| anyhow!("current exe has no parent directory"))?
        .join("deskpty-helper.exe");
    if !path.is_file() {
        bail!("helper executable is missing: {}", path.display());
    }
    Ok(path)
}

fn accept_helper(
    listener: interprocess::local_socket::Listener,
    expected_nonce: Nonce,
) -> Result<Stream> {
    let (tx, rx) = std::sync::mpsc::channel();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = match stream.context("accept desktop helper") {
                Ok(stream) => stream,
                Err(error) => {
                    let _ = tx.send(Err(error));
                    return;
                }
            };

            match read_frame(&mut stream) {
                Ok(Some(Frame::Hello(nonce))) if nonce == expected_nonce => {
                    let _ = tx.send(Ok(stream));
                    return;
                }
                Ok(Some(Frame::Hello(_))) => continue,
                Ok(Some(_)) => continue,
                Ok(None) => continue,
                Err(_) => continue,
            }
        }

        let _ = tx.send(Err(anyhow!("desktop helper did not connect")));
    });

    rx.recv_timeout(Duration::from_secs(15))
        .context("timed out waiting for desktop helper to connect")?
}

fn spawn_input_thread(writer: Arc<Mutex<Stream>>) {
    thread::spawn(move || {
        let mut stdin = std::io::stdin().lock();
        let mut buf = [0_u8; 8192];
        loop {
            let read = match stdin.read(&mut buf) {
                Ok(0) => {
                    if let Ok(mut stream) = writer.lock() {
                        let _ = write_frame(&mut *stream, &Frame::StdinEof);
                    }
                    break;
                }
                Ok(read) => read,
                Err(_) => break,
            };

            let Ok(mut stream) = writer.lock() else {
                break;
            };
            if write_frame(&mut *stream, &Frame::Stdin(buf[..read].to_vec())).is_err() {
                break;
            }
        }
    });
}

fn spawn_resize_thread(writer: Arc<Mutex<Stream>>) {
    thread::spawn(move || {
        let mut last_size = current_terminal_size();
        loop {
            thread::sleep(Duration::from_millis(250));
            let size = current_terminal_size();
            if size != last_size {
                last_size = size;
                let Ok(mut stream) = writer.lock() else {
                    break;
                };
                if write_frame(
                    &mut *stream,
                    &Frame::Resize {
                        cols: size.0,
                        rows: size.1,
                    },
                )
                .is_err()
                {
                    break;
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_io_mode_is_pty() {
        let cli = Cli::try_parse_from(["deskpty", "echo", "hi"]).unwrap();
        assert!(!cli.pty);
        assert!(!cli.stdio);
        assert_eq!(cli.io_mode(), IoMode::Pty);
    }

    #[test]
    fn explicit_pty_flag_sets_pty_mode() {
        let cli = Cli::try_parse_from(["deskpty", "--pty", "echo", "hi"]).unwrap();
        assert!(cli.pty);
        assert_eq!(cli.io_mode(), IoMode::Pty);
    }

    #[test]
    fn stdio_flag_sets_stdio_mode() {
        let cli = Cli::try_parse_from(["deskpty", "--stdio", "echo", "hi"]).unwrap();
        assert!(cli.stdio);
        assert_eq!(cli.io_mode(), IoMode::Stdio);
    }

    #[test]
    fn both_io_flags_error() {
        assert!(Cli::try_parse_from(["deskpty", "--pty", "--stdio", "echo"]).is_err());
    }

    #[test]
    fn user_flag_is_parsed() {
        let cli = Cli::try_parse_from([
            "deskpty",
            "--user",
            r"TARIK02-DESKTOP\tarik02",
            "--stdio",
            "pwsh",
            "-c",
            "1",
        ])
        .unwrap();
        assert_eq!(cli.user.as_deref(), Some(r"TARIK02-DESKTOP\tarik02"));
    }

    #[test]
    fn cwd_and_command_parsing() {
        let cli = Cli::try_parse_from([
            "deskpty", "--cwd", r"C:\work", "--", "pwsh", "-File", "x.ps1",
        ])
        .unwrap();
        assert_eq!(cli.cwd.as_deref(), Some(r"C:\work"));
        assert_eq!(
            cli.command,
            vec!["pwsh".to_string(), "-File".to_string(), "x.ps1".to_string()]
        );
    }
}
