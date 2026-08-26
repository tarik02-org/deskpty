use std::io::{Read, Write};

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};

pub const NONCE_LEN: usize = 16;
pub type Nonce = [u8; NONCE_LEN];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum IoMode {
    #[default]
    Pty,
    Stdio,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct RunConfig {
    pub cwd: String,
    pub command: String,
    pub args: Vec<String>,
    pub cols: u16,
    pub rows: u16,
    pub io_mode: IoMode,
}

#[derive(Debug, Serialize, Deserialize)]
pub enum Frame {
    Hello(Nonce),
    Config(RunConfig),
    Stdin(Vec<u8>),
    StdinEof,
    Terminate,
    Output(Vec<u8>),
    Stderr(Vec<u8>),
    Resize { cols: u16, rows: u16 },
    Exit(u32),
}

pub fn write_frame(stream: &mut impl Write, frame: &Frame) -> Result<()> {
    let payload = bincode::serde::encode_to_vec(frame, bincode::config::standard())?;
    stream.write_all(&(payload.len() as u32).to_le_bytes())?;
    stream.write_all(&payload)?;
    stream.flush()?;
    Ok(())
}

pub fn read_frame(stream: &mut impl Read) -> Result<Option<Frame>> {
    let mut len = [0_u8; 4];
    match stream.read_exact(&mut len) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(error) => return Err(error.into()),
    }

    let len = u32::from_le_bytes(len) as usize;
    if len > 16 * 1024 * 1024 {
        bail!("frame too large: {len}");
    }

    let mut payload = vec![0_u8; len];
    stream.read_exact(&mut payload)?;
    let (frame, _) = bincode::serde::decode_from_slice(&payload, bincode::config::standard())?;
    Ok(Some(frame))
}

pub fn random_nonce() -> Result<Nonce> {
    let mut nonce = [0_u8; NONCE_LEN];
    if let Err(error) = getrandom::fill(&mut nonce) {
        bail!("generate random nonce: {error}");
    }
    Ok(nonce)
}

pub fn nonce_to_hex(nonce: &Nonce) -> String {
    let mut hex = String::with_capacity(NONCE_LEN * 2);
    for byte in nonce {
        use std::fmt::Write as _;
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

pub fn nonce_from_hex(hex: &str) -> Result<Nonce> {
    if hex.len() != NONCE_LEN * 2 {
        bail!("expected {} hex nonce characters", NONCE_LEN * 2);
    }

    let mut nonce = [0_u8; NONCE_LEN];
    for (index, chunk) in hex.as_bytes().chunks_exact(2).enumerate() {
        let high = hex_digit(chunk[0])?;
        let low = hex_digit(chunk[1])?;
        nonce[index] = (high << 4) | low;
    }
    Ok(nonce)
}

fn hex_digit(byte: u8) -> Result<u8> {
    match byte {
        b'0'..=b'9' => Ok(byte - b'0'),
        b'a'..=b'f' => Ok(byte - b'a' + 10),
        b'A'..=b'F' => Ok(byte - b'A' + 10),
        _ => bail!("invalid hex digit"),
    }
}

#[cfg(test)]
mod tests {
    use super::{IoMode, RunConfig, nonce_from_hex, nonce_to_hex};

    #[test]
    fn run_config_io_mode_defaults_to_pty() {
        let config = RunConfig {
            cwd: ".".to_string(),
            command: "echo".to_string(),
            args: vec![],
            cols: 80,
            rows: 24,
            io_mode: IoMode::default(),
        };
        assert_eq!(config.io_mode, IoMode::Pty);
    }

    #[test]
    fn nonce_hex_round_trips() {
        let nonce = [
            0x00, 0x01, 0x02, 0x03, 0x10, 0x11, 0x7f, 0x80, 0xfe, 0xff, 0x42, 0x24, 0xaa, 0xbb,
            0xcc, 0xdd,
        ];

        let hex = nonce_to_hex(&nonce);

        assert_eq!(hex, "0001020310117f80feff4224aabbccdd");
        assert_eq!(nonce_from_hex(&hex).unwrap(), nonce);
    }

    #[test]
    fn nonce_hex_rejects_wrong_length() {
        assert!(nonce_from_hex("abc").is_err());
    }

    #[test]
    fn nonce_hex_rejects_invalid_digits() {
        assert!(nonce_from_hex("0001020310117f80feff4224aabbccdg").is_err());
    }
}
