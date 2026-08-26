use std::{
    io::{Read, Write},
    os::windows::{io::AsRawHandle, process::CommandExt},
    process::{Command, Stdio},
    sync::{Arc, Mutex, mpsc},
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow, bail};
use interprocess::local_socket::{GenericNamespaced, Stream, prelude::*};
use portable_pty::{CommandBuilder, PtySize, native_pty_system};

use crate::{
    job::ChildJob,
    protocol::{Frame, IoMode, Nonce, RunConfig, read_frame, write_frame},
};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub fn run(socket_name: String, handshake_nonce: Nonce) -> Result<()> {
    let name = socket_name.to_ns_name::<GenericNamespaced>()?;
    let mut stream = Stream::connect(name).context("connect to local socket")?;
    write_frame(&mut stream, &Frame::Hello(handshake_nonce)).context("send helper handshake")?;
    let Some(Frame::Config(config)) = read_frame(&mut stream)? else {
        bail!("expected config frame");
    };
    match config.io_mode {
        IoMode::Pty => run_pty(config, stream),
        IoMode::Stdio => run_stdio(config, stream),
    }
}

fn run_pty(config: RunConfig, stream: Stream) -> Result<()> {
    let pty_system = native_pty_system();
    let pair = pty_system
        .openpty(PtySize {
            rows: config.rows,
            cols: config.cols,
            pixel_width: 0,
            pixel_height: 0,
        })
        .context("open pty")?;

    let mut cmd = CommandBuilder::new(&config.command);
    cmd.args(&config.args);
    cmd.cwd(&config.cwd);

    let mut child = pair.slave.spawn_command(cmd).context("spawn pty child")?;
    let child_job = Arc::new(ChildJob::create_and_assign(
        child
            .as_raw_handle()
            .ok_or_else(|| anyhow!("pty child did not expose a process handle"))?,
    )?);
    drop(pair.slave);

    let mut reader = pair.master.try_clone_reader().context("clone pty reader")?;
    let mut pty_writer = pair.master.take_writer().context("take pty writer")?;
    let master = Arc::new(Mutex::new(pair.master));
    let killer = Arc::new(Mutex::new(child.clone_killer()));
    let (mut inbound, mut outbound) = stream.split();

    let (frame_tx, frame_rx) = mpsc::channel::<Frame>();
    let writer_thread = thread::spawn(move || {
        for frame in frame_rx {
            if write_frame(&mut outbound, &frame).is_err() {
                break;
            }
        }
    });

    let output_tx = frame_tx.clone();
    let output_thread = thread::spawn(move || {
        let mut buf = [0_u8; 8192];
        loop {
            let read = match reader.read(&mut buf) {
                Ok(0) => break,
                Ok(read) => read,
                Err(_) => break,
            };
            if output_tx.send(Frame::Output(buf[..read].to_vec())).is_err() {
                break;
            }
        }
    });

    let input_master = Arc::clone(&master);
    let input_job = Arc::clone(&child_job);
    let input_killer = Arc::clone(&killer);
    let input_thread = thread::spawn(move || {
        loop {
            let frame = match read_frame(&mut inbound) {
                Ok(Some(frame)) => frame,
                Ok(None) => {
                    terminate_pty_child(&input_job, &input_killer);
                    break;
                }
                Err(_) => {
                    terminate_pty_child(&input_job, &input_killer);
                    break;
                }
            };

            match frame {
                Frame::Stdin(payload)
                    if pty_writer.write_all(&payload).is_err() || pty_writer.flush().is_err() =>
                {
                    terminate_pty_child(&input_job, &input_killer);
                    break;
                }
                Frame::Stdin(_) => {
                    // Successfully forwarded to the PTY.
                }
                Frame::Terminate => {
                    terminate_pty_child(&input_job, &input_killer);
                    break;
                }
                Frame::Resize { cols, rows } => {
                    if let Ok(master) = input_master.lock() {
                        let _ = master.resize(PtySize {
                            rows,
                            cols,
                            pixel_width: 0,
                            pixel_height: 0,
                        });
                    }
                }
                _ => {}
            }
        }
    });

    let status = child.wait().context("wait for child")?;

    let deadline = Instant::now() + Duration::from_secs(2);
    while !output_thread.is_finished() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(20));
    }
    if output_thread.is_finished() {
        let _ = output_thread.join();
    }
    let _ = frame_tx.send(Frame::Exit(status.exit_code()));
    drop(frame_tx);

    let deadline = Instant::now() + Duration::from_secs(2);
    while !writer_thread.is_finished() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(20));
    }
    if writer_thread.is_finished() {
        let _ = writer_thread.join();
    }
    if input_thread.is_finished() {
        let _ = input_thread.join();
    }
    Ok(())
}

fn run_stdio(config: RunConfig, stream: Stream) -> Result<()> {
    let mut child = Command::new(&config.command)
        .args(&config.args)
        .current_dir(&config.cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .context("spawn stdio child")?;

    let child_job = Arc::new(ChildJob::create_and_assign(child.as_raw_handle())?);
    let child_stdin = child.stdin.take().context("take child stdin")?;
    let mut child_stdout = child.stdout.take().context("take child stdout")?;
    let mut child_stderr = child.stderr.take().context("take child stderr")?;
    let child = Arc::new(Mutex::new(child));
    let (mut inbound, mut outbound) = stream.split();

    let (frame_tx, frame_rx) = mpsc::channel::<Frame>();
    let writer_thread = thread::spawn(move || {
        for frame in frame_rx {
            if write_frame(&mut outbound, &frame).is_err() {
                break;
            }
        }
    });

    let output_tx = frame_tx.clone();
    let stdout_thread = thread::spawn(move || {
        let mut buf = [0_u8; 8192];
        loop {
            let read = match child_stdout.read(&mut buf) {
                Ok(0) => break,
                Ok(read) => read,
                Err(_) => break,
            };
            if output_tx.send(Frame::Output(buf[..read].to_vec())).is_err() {
                break;
            }
        }
    });

    let output_tx = frame_tx.clone();
    let stderr_thread = thread::spawn(move || {
        let mut buf = [0_u8; 8192];
        loop {
            let read = match child_stderr.read(&mut buf) {
                Ok(0) => break,
                Ok(read) => read,
                Err(_) => break,
            };
            if output_tx.send(Frame::Stderr(buf[..read].to_vec())).is_err() {
                break;
            }
        }
    });

    let input_job = Arc::clone(&child_job);
    let input_thread = thread::spawn(move || {
        let mut child_stdin = Some(child_stdin);
        loop {
            let frame = match read_frame(&mut inbound) {
                Ok(Some(frame)) => frame,
                Ok(None) => {
                    terminate_stdio_child(&input_job);
                    break;
                }
                Err(_) => {
                    terminate_stdio_child(&input_job);
                    break;
                }
            };

            match frame {
                Frame::Stdin(payload) => {
                    let Some(child_stdin) = child_stdin.as_mut() else {
                        continue;
                    };
                    if child_stdin.write_all(&payload).is_err() || child_stdin.flush().is_err() {
                        terminate_stdio_child(&input_job);
                        break;
                    }
                }
                Frame::StdinEof => {
                    child_stdin = None;
                }
                Frame::Terminate => {
                    terminate_stdio_child(&input_job);
                    break;
                }
                Frame::Resize { .. } => {}
                _ => {}
            }
        }
    });

    let status = child
        .lock()
        .map_err(|_| anyhow!("child mutex poisoned"))?
        .wait()
        .context("wait for child")?;

    let deadline = Instant::now() + Duration::from_secs(2);
    while (!stdout_thread.is_finished() || !stderr_thread.is_finished())
        && Instant::now() < deadline
    {
        thread::sleep(Duration::from_millis(20));
    }
    if stdout_thread.is_finished() {
        let _ = stdout_thread.join();
    }
    if stderr_thread.is_finished() {
        let _ = stderr_thread.join();
    }

    let exit_code = status.code().unwrap_or(1) as u32;
    let _ = frame_tx.send(Frame::Exit(exit_code));
    drop(frame_tx);

    let deadline = Instant::now() + Duration::from_secs(2);
    while !writer_thread.is_finished() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(20));
    }
    if writer_thread.is_finished() {
        let _ = writer_thread.join();
    }
    if input_thread.is_finished() {
        let _ = input_thread.join();
    }
    Ok(())
}

fn terminate_pty_child(
    job: &ChildJob,
    killer: &Arc<Mutex<Box<dyn portable_pty::ChildKiller + Send + Sync>>>,
) {
    job.terminate(130);

    if let Ok(mut killer) = killer.lock() {
        let _ = killer.kill();
    }
}

fn terminate_stdio_child(job: &ChildJob) {
    job.terminate(130);
}
