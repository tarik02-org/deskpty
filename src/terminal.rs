use std::io::{self, IsTerminal};

use terminal_size::{Height, Width, terminal_size};

pub struct RawModeGuard {
    enabled: bool,
}

impl RawModeGuard {
    pub fn enable() -> Self {
        if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
            return Self { enabled: false };
        }

        Self {
            enabled: crossterm::terminal::enable_raw_mode().is_ok(),
        }
    }
}

impl Drop for RawModeGuard {
    fn drop(&mut self) {
        if self.enabled {
            let _ = crossterm::terminal::disable_raw_mode();
        }
    }
}

pub fn current_terminal_size() -> (u16, u16) {
    terminal_size()
        .map(|(Width(cols), Height(rows))| (cols.max(20), rows.max(5)))
        .unwrap_or((120, 30))
}
