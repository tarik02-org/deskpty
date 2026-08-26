use std::{mem::ManuallyDrop, path::Path, ptr::null_mut};

use anyhow::{Context, Result, anyhow};
use windows::{
    Win32::System::{
        Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, CoInitializeEx, CoUninitialize},
        TaskScheduler::{
            IActionCollection, IExecAction, IPrincipal, IRegisteredTask, ITaskDefinition,
            ITaskFolder, ITaskService, TASK_ACTION_EXEC, TASK_CREATE_OR_UPDATE,
            TASK_LOGON_INTERACTIVE_TOKEN, TASK_RUNLEVEL_HIGHEST, TASK_RUNLEVEL_LUA,
            TASK_RUNLEVEL_TYPE, TaskScheduler,
        },
        Variant::{VARIANT, VT_BSTR, VariantClear},
    },
    core::{BSTR, Interface},
};
use windows_sys::Win32::{
    Foundation::{CloseHandle, HANDLE},
    Security::{
        Authentication::Identity::{GetUserNameExW, NameSamCompatible},
        GetTokenInformation, ImpersonateLoggedOnUser, RevertToSelf, TOKEN_ELEVATION, TOKEN_QUERY,
        TokenElevation,
    },
    System::{
        RemoteDesktop::{WTSGetActiveConsoleSessionId, WTSQueryUserToken},
        Threading::{GetCurrentProcess, OpenProcessToken},
    },
};

pub fn start_in_desktop_session(
    exe: &Path,
    socket_name: &str,
    handshake_nonce: &str,
    user_override: Option<&str>,
) -> Result<ScheduledTaskGuard> {
    let exe = exe.to_str().ok_or_else(|| anyhow!("non-utf8 exe path"))?;
    let task_name = format!("deskpty-{}", std::process::id());
    let user = resolve_task_user(user_override).context("resolve scheduled task user")?;
    let scheduler = TaskSchedulerClient::connect().context("connect to Task Scheduler COM")?;

    let definition = scheduler
        .new_task(exe, socket_name, handshake_nonce, &user)
        .context("create interactive scheduled task definition")?;
    let task = scheduler
        .register_task(&task_name, &definition, &user)
        .context("register interactive scheduled task")?;

    scheduler
        .run_task(&task)
        .context("run interactive scheduled task")?;
    Ok(ScheduledTaskGuard {
        task_name,
        scheduler,
    })
}

fn resolve_task_user(user_override: Option<&str>) -> Result<String> {
    if let Some(user) = user_override.map(str::trim).filter(|user| !user.is_empty()) {
        return Ok(user.to_string());
    }
    task_user()
}

fn task_user() -> Result<String> {
    let current = current_task_user()?;
    if is_service_account(&current) {
        active_console_user()
            .with_context(|| format!("resolve active console user while running as {current}"))
    } else {
        Ok(current)
    }
}

fn is_service_account(user: &str) -> bool {
    let normalized = user.to_ascii_uppercase().replace('/', "\\");
    normalized.ends_with("\\SYSTEM")
        || normalized == "SYSTEM"
        || normalized.ends_with("\\LOCAL SERVICE")
        || normalized.ends_with("\\NETWORK SERVICE")
}

fn active_console_user() -> Result<String> {
    let session_id = unsafe { WTSGetActiveConsoleSessionId() };
    if session_id == u32::MAX {
        return Err(anyhow!("no active console session"));
    }

    let mut token = null_mut();
    let ok = unsafe { WTSQueryUserToken(session_id, &mut token) };
    if ok == 0 {
        return Err(std::io::Error::last_os_error()).context("query active session user token");
    }
    let token = HandleGuard(token);

    if unsafe { ImpersonateLoggedOnUser(token.0) } == 0 {
        return Err(std::io::Error::last_os_error()).context("impersonate active console user");
    }
    let user = current_task_user();
    if unsafe { RevertToSelf() } == 0 {
        return Err(std::io::Error::last_os_error()).context("revert impersonation");
    }
    user
}

fn current_task_user() -> Result<String> {
    let mut len = 0_u32;
    unsafe {
        let _ = GetUserNameExW(NameSamCompatible, null_mut(), &mut len);
    }
    if len == 0 {
        return Err(std::io::Error::last_os_error()).context("query current user name length");
    }

    let mut buf = vec![0_u16; len as usize];
    let ok = unsafe { GetUserNameExW(NameSamCompatible, buf.as_mut_ptr(), &mut len) };
    if !ok {
        return Err(std::io::Error::last_os_error()).context("query current user name");
    }

    buf.truncate(len as usize);
    while buf.last() == Some(&0) {
        buf.pop();
    }
    String::from_utf16(&buf).context("decode current user name")
}

struct TaskSchedulerClient {
    service: ITaskService,
    root: ITaskFolder,
    _com: ComGuard,
}

impl TaskSchedulerClient {
    fn connect() -> Result<Self> {
        let com = ComGuard::initialize()?;
        let service: ITaskService =
            unsafe { CoCreateInstance(&TaskScheduler, None, CLSCTX_INPROC_SERVER) }
                .context("create TaskScheduler COM instance")?;
        unsafe {
            service
                .Connect(
                    &VARIANT::default(),
                    &VARIANT::default(),
                    &VARIANT::default(),
                    &VARIANT::default(),
                )
                .context("connect TaskScheduler service")?;
        }
        let root = unsafe { service.GetFolder(&BSTR::from(r"\")) }
            .context("open root Task Scheduler folder")?;
        Ok(Self {
            service,
            root,
            _com: com,
        })
    }

    fn new_task(
        &self,
        exe: &str,
        socket_name: &str,
        handshake_nonce: &str,
        user: &str,
    ) -> Result<ITaskDefinition> {
        let definition = unsafe { self.service.NewTask(0) }.context("create task definition")?;
        configure_principal(
            &unsafe { definition.Principal() }.context("get task principal")?,
            user,
        )?;
        configure_actions(
            &unsafe { definition.Actions() }.context("get task actions")?,
            exe,
            socket_name,
            handshake_nonce,
        )?;
        Ok(definition)
    }

    fn register_task(
        &self,
        task_name: &str,
        definition: &ITaskDefinition,
        user: &str,
    ) -> Result<IRegisteredTask> {
        let empty = VARIANT::default();
        let user = BstrVariant::new(user);
        unsafe {
            self.root.RegisterTaskDefinition(
                &BSTR::from(task_name),
                definition,
                TASK_CREATE_OR_UPDATE.0,
                &user.variant,
                &empty,
                TASK_LOGON_INTERACTIVE_TOKEN,
                &empty,
            )
        }
        .context("register task definition")
    }

    fn run_task(&self, task: &IRegisteredTask) -> Result<()> {
        unsafe { task.Run(&VARIANT::default()) }
            .map(|_| ())
            .context("run registered task")
    }

    fn delete_task(&self, task_name: &str) {
        let _ = unsafe { self.root.DeleteTask(&BSTR::from(task_name), 0) };
    }
}

fn configure_principal(principal: &IPrincipal, user: &str) -> Result<()> {
    unsafe {
        principal
            .SetUserId(&BSTR::from(user))
            .context("set task user id")?;
        principal
            .SetLogonType(TASK_LOGON_INTERACTIVE_TOKEN)
            .context("set task interactive logon")?;
        principal
            .SetRunLevel(current_task_run_level())
            .context("set task run level")?;
    }
    Ok(())
}

fn configure_actions(
    actions: &IActionCollection,
    exe: &str,
    socket_name: &str,
    handshake_nonce: &str,
) -> Result<()> {
    unsafe {
        actions.Clear().context("clear task actions")?;
        let action = actions
            .Create(TASK_ACTION_EXEC)
            .context("create exec action")?;
        let exec: IExecAction = action.cast().context("cast action to exec action")?;
        exec.SetPath(&BSTR::from(exe)).context("set exec path")?;
        exec.SetArguments(&BSTR::from(format!(
            "{} {}",
            quote_windows_arg(socket_name),
            quote_windows_arg(handshake_nonce)
        )))
        .context("set exec arguments")?;
    }
    Ok(())
}

fn quote_windows_arg(value: &str) -> String {
    format!(r#""{}""#, value.replace('"', r#"\""#))
}

fn current_task_run_level() -> TASK_RUNLEVEL_TYPE {
    if current_process_is_elevated().unwrap_or(true) {
        TASK_RUNLEVEL_HIGHEST
    } else {
        TASK_RUNLEVEL_LUA
    }
}

fn current_process_is_elevated() -> Result<bool> {
    let mut token: HANDLE = std::ptr::null_mut();
    let opened = unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) };
    if opened == 0 {
        return Err(std::io::Error::last_os_error()).context("open process token");
    }
    let token = HandleGuard(token);

    let mut elevation = TOKEN_ELEVATION::default();
    let mut returned = 0_u32;
    let ok = unsafe {
        GetTokenInformation(
            token.0,
            TokenElevation,
            &mut elevation as *mut _ as *mut _,
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut returned,
        )
    };
    if ok == 0 {
        return Err(std::io::Error::last_os_error()).context("query token elevation");
    }

    Ok(elevation.TokenIsElevated != 0)
}

struct HandleGuard(HANDLE);

impl Drop for HandleGuard {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(self.0) };
    }
}

struct BstrVariant {
    variant: VARIANT,
}

impl BstrVariant {
    fn new(value: &str) -> Self {
        let mut variant = VARIANT::default();
        unsafe {
            let inner = &mut variant.Anonymous.Anonymous;
            inner.vt = VT_BSTR;
            inner.Anonymous.bstrVal = ManuallyDrop::new(BSTR::from(value));
        }
        Self { variant }
    }
}

impl Drop for BstrVariant {
    fn drop(&mut self) {
        let _ = unsafe { VariantClear(&mut self.variant) };
    }
}

struct ComGuard;

impl ComGuard {
    fn initialize() -> Result<Self> {
        unsafe {
            CoInitializeEx(None, Default::default()).ok()?;
        }
        Ok(Self)
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        unsafe {
            CoUninitialize();
        }
    }
}

pub struct ScheduledTaskGuard {
    task_name: String,
    scheduler: TaskSchedulerClient,
}

impl Drop for ScheduledTaskGuard {
    fn drop(&mut self) {
        self.scheduler.delete_task(&self.task_name);
    }
}
