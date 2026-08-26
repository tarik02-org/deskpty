#[cfg(windows)]
use anyhow::Result;

#[cfg(windows)]
fn main() -> Result<()> {
    deskpty::client::run()
}

#[cfg(not(windows))]
fn main() {
    eprintln!("deskpty is Windows-only and requires ConPTY.");
    std::process::exit(1);
}
