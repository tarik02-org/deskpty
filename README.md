# deskpty

Run a command in the logged-in Windows desktop session while relaying a real
ConPTY stream back to the caller.

Windows only. This tool depends on Windows Task Scheduler COM, Windows Job
Objects, and ConPTY.

This is intended for SSH/Zed workflows where a GUI process must create its
window on the physical desktop, but stdout/stdin/control should remain attached
to the remote terminal.

## Requirements

- Windows 10 version 1809 or newer, Windows 11, or Windows Server 2019 or newer
- An active logged-in desktop session for the current user
- Task Scheduler service enabled
- `deskpty.exe` and `deskpty-helper.exe` in the same directory

## Usage

```powershell
deskpty.exe [--cwd DIR] [--pty | --stdio] -- COMMAND [ARGS...]
```

### I/O modes

- **`--pty`** (default) — allocate a Windows ConPTY and relay terminal bytes,
  including resize events. Use for interactive terminal programs.
- **`--stdio`** — spawn the command with piped stdin/stdout/stderr and relay
  plain bytes with no PTY or terminal escape sequences. Use for scripted
  query/output workflows (for example `pwsh -File script.ps1 -Query`).

If neither flag is given, `--pty` behavior is used.

Example:

```powershell
deskpty.exe --cwd C:\Users\tarik02\Projects\c3\c3.ui-poc -- mise ui:dev
deskpty.exe --stdio -- pwsh -NoProfile -File query.ps1 -Query
```

The client uses Task Scheduler COM to create a transient interactive scheduled
task for the current user. The task starts `deskpty-helper.exe`, a
GUI-subsystem helper, so no console window is shown on the desktop. The helper
creates a Windows ConPTY, launches the command inside it through `portable-pty`,
and relays framed control and PTY bytes over an `interprocess` local socket.

Control/data messages are length-prefixed `bincode` frames. Terminal output is
proxied through unchanged.

The local socket name includes a per-run random nonce, and the helper must echo
a separate per-run handshake nonce before the client sends the command config.

`Ctrl+C` is forwarded to the child PTY as normal input. If the client
disconnects entirely, the desktop helper terminates the child process tree
through a Windows Job Object.

## Build

```powershell
cargo build
```

The debug binary is written to:

```text
target\debug\deskpty.exe
```

## License

MIT

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md) for CI and release workflow details.
