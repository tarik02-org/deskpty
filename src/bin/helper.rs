#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(windows)]
use std::env;

#[cfg(windows)]
use anyhow::{Result, anyhow};

#[cfg(windows)]
fn main() -> Result<()> {
    let mut args = env::args().skip(1);
    let socket_name = args
        .next()
        .ok_or_else(|| anyhow!("missing helper socket name"))?;
    let nonce_hex = args
        .next()
        .ok_or_else(|| anyhow!("missing helper handshake nonce"))?;
    let nonce = deskpty::protocol::nonce_from_hex(&nonce_hex)?;
    deskpty::helper::run(socket_name, nonce)
}

#[cfg(not(windows))]
fn main() {
    eprintln!("deskpty-helper is Windows-only and requires ConPTY.");
    std::process::exit(1);
}
