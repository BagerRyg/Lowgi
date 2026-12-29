use crate::{hid::Event, settings};
use std::{
    backtrace::Backtrace,
    fs::{self, File, OpenOptions},
    io::{self, Write},
    os::windows::io::AsRawHandle,
    panic,
    path::{Path, PathBuf},
    process,
    ptr::null,
    sync::{Mutex, OnceLock},
    thread,
};
use windows_sys::Win32::{
    Foundation::{SYSTEMTIME, WAIT_OBJECT_0},
    System::{
        Diagnostics::Debug::*,
        SystemInformation::GetSystemTime,
        Threading::{GetCurrentProcess, GetCurrentThreadId, INFINITE, WaitForSingleObject},
    },
};

const LIMIT: u64 = 1024 * 1024;
static ROOT: OnceLock<PathBuf> = OnceLock::new();
static WRITER: Mutex<()> = Mutex::new(());
const VERSION: &str = env!("CARGO_PKG_VERSION");

pub fn folder() -> PathBuf {
    settings::dir().join("diagnostics")
}

fn time() -> String {
    let mut t = SYSTEMTIME::default();
    unsafe {
        GetSystemTime(&mut t);
    }
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
        t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond, t.wMilliseconds
    )
}

fn header() -> String {
    format!(
        "{} Lowgi {VERSION} {} pid={}",
        time(),
        std::env::consts::ARCH,
        process::id()
    )
}

fn append(path: &Path, message: &str) -> io::Result<()> {
    if path.metadata().is_ok_and(|m| m.len() >= LIMIT) {
        fs::rename(path, path.with_extension("log.1"))?;
    }
    let mut file = OpenOptions::new().append(true).create(true).open(path)?;
    writeln!(
        file,
        "{} Lowgi {VERSION} pid={} tid={} {}",
        time(),
        process::id(),
        unsafe { GetCurrentThreadId() },
        message.replace(['\r', '\n'], " ")
    )
}

fn record(file: &str, message: &str) {
    if let Some(dir) = ROOT.get() {
        let _lock = WRITER.lock().unwrap_or_else(|e| e.into_inner());
        let path = dir.join(file);
        if let Err(e) = append(&path, message) {
            if e.kind() == io::ErrorKind::NotFound
                && fs::create_dir_all(dir).is_ok()
                && append(&path, message).is_ok()
            {
                return;
            }
            let line = crate::hid::wide(&format!("Lowgi failed to write {file}: {e}. {message}"));
            unsafe {
                OutputDebugStringW(line.as_ptr());
            }
        }
    }
}
pub fn error(message: &str) {
    record("errors.log", message);
}
pub fn debug(message: &str) {
    record("debug.log", message);
}
pub fn event(message: &str) {
    record("events.log", message);
}

fn crash_path(dir: &Path, kind: &str) -> PathBuf {
    dir.join(format!(
        "lowgi-{}-{}-{kind}.txt",
        time().replace(':', "-"),
        process::id()
    ))
}

fn prune(dir: &Path) {
    for ext in ["txt", "dmp"] {
        let mut files: Vec<_> = fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.file_name().and_then(|n| n.to_str()).is_some_and(|s| {
                    s.starts_with("lowgi-20")
                        && (s.ends_with(&format!("-native.{ext}"))
                            || s.ends_with(&format!("-panic.{ext}")))
                })
            })
            .collect();
        files.sort();
        for path in files.iter().rev().skip(9) {
            let _ = fs::remove_file(path);
        }
    }
}

pub fn install(dir: PathBuf) -> io::Result<()> {
    fs::create_dir_all(&dir)?;
    ROOT.set(dir)
        .map_err(|_| io::Error::other("Diagnostics already initialized"))?;
    panic::set_hook(Box::new(|info| {
        // Keep the crash path independent of the normal log lock. Save the
        // location and message first in case stack symbolization itself fails.
        if let Some(dir) = ROOT.get()
            && let Ok(mut file) = File::create(crash_path(dir, "panic"))
        {
            let _ = writeln!(
                file,
                "{}\nthread={:?} tid={}\n{info}",
                header(),
                thread::current().name(),
                unsafe { GetCurrentThreadId() }
            );
            let _ = writeln!(file, "{}", Backtrace::force_capture());
        }
    }));
    if let Err(e) = install_native() {
        error(&format!("Native crash reporter unavailable: {e}"));
    }
    Ok(())
}

pub fn heartbeat() {
    if let Some(dir) = ROOT.get() {
        let tmp = dir.join("heartbeat.tmp");
        if let Err(e) =
            fs::write(&tmp, header()).and_then(|_| fs::rename(tmp, dir.join("heartbeat.txt")))
        {
            error(&format!("Could not update heartbeat: {e}"));
        }
    }
}

pub struct Session;
impl Session {
    pub fn begin() -> (Self, bool) {
        let Some(dir) = ROOT.get() else {
            return (Self, false);
        };
        prune(dir);
        let last = fs::read_to_string(dir.join("heartbeat.txt")).ok();
        if let Some(stamp) = &last {
            error(&format!(
                "Previous session ended without clean shutdown. Last heartbeat: {stamp}"
            ));
        }
        event(&format!("Started {}", header()));
        heartbeat();
        (Self, last.is_some())
    }
}
impl Drop for Session {
    fn drop(&mut self) {
        if let Some(dir) = ROOT.get()
            && !thread::panicking()
        {
            event("Shutdown");
            let _ = fs::remove_file(dir.join("heartbeat.txt"));
        }
    }
}

// Capture the exception by value. The original pointers belong to the faulting
// stack and must never outlive the exception filter.
struct Fault {
    tid: u32,
    code: i32,
    flags: u32,
    address: usize,
    count: u32,
    params: [usize; 15],
    context: CONTEXT,
}
struct Reporter {
    ready: Event,
    done: Event,
    fault: OnceLock<Fault>,
}
static REPORTER: OnceLock<Reporter> = OnceLock::new();

fn install_native() -> io::Result<()> {
    let reporter = Reporter {
        ready: Event::new(true)?,
        done: Event::new(true)?,
        fault: OnceLock::new(),
    };
    REPORTER
        .set(reporter)
        .map_err(|_| io::Error::other("Reporter already installed"))?;
    thread::Builder::new()
        .name("Lowgi crash reporter".into())
        .spawn(|| {
            let Some(r) = REPORTER.get() else {
                return;
            };
            if unsafe { WaitForSingleObject(r.ready.raw(), INFINITE) } == WAIT_OBJECT_0
                && let (Some(dir), Some(fault)) = (ROOT.get(), r.fault.get())
            {
                write_native(dir, fault);
                r.done.signal();
            }
        })?;
    unsafe {
        SetUnhandledExceptionFilter(Some(exception_filter));
    }
    Ok(())
}

unsafe extern "system" fn exception_filter(p: *const EXCEPTION_POINTERS) -> i32 {
    let Some(r) = REPORTER.get() else {
        return EXCEPTION_CONTINUE_SEARCH;
    };
    let Some(p) = (unsafe { p.as_ref() }) else {
        return EXCEPTION_CONTINUE_SEARCH;
    };
    let (Some(rec), Some(ctx)) =
        (unsafe { (p.ExceptionRecord.as_ref(), p.ContextRecord.as_ref()) })
    else {
        return EXCEPTION_CONTINUE_SEARCH;
    };
    let fault = Fault {
        tid: unsafe { GetCurrentThreadId() },
        code: rec.ExceptionCode,
        flags: rec.ExceptionFlags,
        address: rec.ExceptionAddress as usize,
        count: rec.NumberParameters,
        params: rec.ExceptionInformation,
        context: *ctx,
    };
    if r.fault.set(fault).is_err() {
        return EXCEPTION_CONTINUE_SEARCH;
    }
    r.ready.signal();
    if unsafe { WaitForSingleObject(r.done.raw(), 8000) } == WAIT_OBJECT_0 {
        EXCEPTION_EXECUTE_HANDLER
    } else {
        EXCEPTION_CONTINUE_SEARCH
    }
}

fn write_native(dir: &Path, f: &Fault) {
    let path = crash_path(dir, "native");
    let mut report = File::create(&path).ok();
    if let Some(file) = &mut report {
        let _ = writeln!(
            file,
            "{}\nNative exception {:#010x} at {:#x} tid={}",
            header(),
            f.code,
            f.address,
            f.tid
        );
    }
    let mut record = EXCEPTION_RECORD {
        ExceptionCode: f.code,
        ExceptionFlags: f.flags,
        ExceptionAddress: f.address as _,
        NumberParameters: f.count,
        ExceptionInformation: f.params,
        ..Default::default()
    };
    let mut context = f.context;
    let mut pointers = EXCEPTION_POINTERS {
        ExceptionRecord: &mut record,
        ContextRecord: &mut context,
    };
    let info = MINIDUMP_EXCEPTION_INFORMATION {
        ThreadId: f.tid,
        ExceptionPointers: &mut pointers,
        ClientPointers: 0,
    };
    let result = File::create(path.with_extension("dmp")).and_then(|file| {
        let ok = unsafe {
            MiniDumpWriteDump(
                GetCurrentProcess(),
                process::id(),
                file.as_raw_handle(),
                MiniDumpNormal,
                &info,
                null(),
                null(),
            )
        };
        if ok == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    });
    if let Err(e) = result
        && let Some(file) = &mut report
    {
        let _ = writeln!(file, "Minidump failed: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_and_shutdown() {
        // Run the two intentional failures in isolated copies of the test
        // binary. Never install process-wide hooks in the main test runner.
        if let Some(dir) = std::env::var_os("LOWGI_TEST_DIAGNOSTICS") {
            let mode = std::env::var("LOWGI_TEST_MODE").unwrap();
            install(PathBuf::from(dir)).unwrap();
            let (_session, unclean) = Session::begin();
            assert_eq!(unclean, mode != "panic");
            error("test error with debug off");
            match mode.as_str() {
                "panic" => panic!("test panic"),
                "native" => unsafe {
                    SetErrorMode(SEM_NOGPFAULTERRORBOX);
                    RaiseException(0xe0420128, 0, 0, null());
                },
                _ => {}
            }
            return;
        }
        let dir = std::env::temp_dir().join(format!(
            "lowgi-test-{}-{}",
            process::id(),
            time().replace(':', "-")
        ));
        fs::create_dir(&dir).unwrap();
        let output = |mode: &str| {
            process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "diagnostics::tests::reports_and_shutdown",
                    "--nocapture",
                ])
                .env("LOWGI_TEST_DIAGNOSTICS", &dir)
                .env("LOWGI_TEST_MODE", mode)
                .output()
                .unwrap()
                .status
        };
        let find = |suffix: &str| {
            fs::read_dir(&dir)
                .unwrap()
                .flatten()
                .find(|f| f.file_name().to_string_lossy().ends_with(suffix))
                .expect(suffix)
                .path()
        };
        assert!(!output("panic").success());
        let text = fs::read_to_string(find("-panic.txt")).unwrap();
        assert!(text.contains("test panic") && text.contains("diagnostics.rs"));
        assert!(dir.join("heartbeat.txt").exists());
        assert!(!output("native").success());
        assert!(
            fs::read_to_string(find("-native.txt"))
                .unwrap()
                .contains("0xe0420128")
        );
        assert!(fs::read(find("-native.dmp")).unwrap().starts_with(b"MDMP"));
        assert!(output("clean").success());
        assert!(!dir.join("heartbeat.txt").exists());
        let log = dir.join("errors.log");
        let messages = fs::read_to_string(&log).unwrap();
        assert!(
            messages.contains("test error with debug off")
                && messages.contains("without clean shutdown")
        );
        assert!(!dir.join("debug.log").exists());
        File::create(&log).unwrap().set_len(LIMIT).unwrap();
        append(&log, "after rotation").unwrap();
        assert_eq!(find("errors.log.1").metadata().unwrap().len(), LIMIT);
        assert!(fs::read_to_string(log).unwrap().contains("after rotation"));
        for file in fs::read_dir(&dir).unwrap().flatten() {
            fs::remove_file(file.path()).unwrap();
        }
        fs::remove_dir(dir).unwrap();
    }
}
