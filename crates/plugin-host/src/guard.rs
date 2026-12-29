//! Keeps what plugins do wrong away from everything else.

use busmix_plugin_link::Memory;
use std::cell::Cell;
use std::fs::File;
use std::sync::Arc;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::SeqCst};

thread_local! {
    /// The plugin this thread is in
    static CURRENT: Cell<u64> = const { Cell::new(0) };
    static MAIN: Cell<bool> = const { Cell::new(false) };
}
/// The plugin whose window was used last: what happens in the main thread between calls is most likely its doing
static WINDOW: AtomicU64 = AtomicU64::new(0);
static MEMORY: OnceLock<Arc<Memory>> = OnceLock::new();

/// Notes which plugin is to blame for what happens in `call`.
pub fn within<T>(key: u64, call: impl FnOnce() -> T) -> T {
    struct Back(u64);
    impl Drop for Back {
        fn drop(&mut self) {
            CURRENT.set(self.0);
        }
    }
    let _back = Back(CURRENT.replace(key));
    call()
}

pub fn window(key: u64) {
    WINDOW.store(key, SeqCst);
}

/// Ends the program at once when it crashes, without the system's crash window, and tells the mixer why.
pub fn watch(memory: Arc<Memory>) {
    let _ = MEMORY.set(memory);
    MAIN.set(true);
    system::watch();
}

/// The same without a mixer to tell.
pub fn quiet() {
    system::watch();
}

/// Called wherever it crashed: may do next to nothing.
fn crashed() -> ! {
    let mut key = CURRENT.try_with(Cell::get).unwrap_or(0);
    if key == 0 && MAIN.try_with(Cell::get).unwrap_or(false) {
        key = WINDOW.load(SeqCst);
    }
    if let Some(memory) = MEMORY.get() {
        memory.culprit().store(key, SeqCst);
    }
    system::end(70)
}

/// Ends the program without giving plugins another turn.
pub fn end(code: i32) -> ! {
    system::end(code)
}

/// The program's output, for messages only: what plugins print goes nowhere.
pub fn take_output() -> File {
    system::take_output()
}

pub use system::{hurry, real_time};

#[cfg(target_os = "macos")]
mod system {
    use std::fs::File;
    use std::os::fd::FromRawFd;

    extern "C" fn on_signal(_: libc::c_int) {
        super::crashed()
    }

    pub fn watch() {
        for signal in
            [libc::SIGSEGV, libc::SIGBUS, libc::SIGILL, libc::SIGFPE, libc::SIGABRT, libc::SIGTRAP, libc::SIGSYS]
        {
            unsafe {
                let mut action: libc::sigaction = std::mem::zeroed();
                action.sa_sigaction = on_signal as extern "C" fn(libc::c_int) as usize;
                // the stack may be what's used up
                action.sa_flags = libc::SA_ONSTACK;
                libc::sigaction(signal, &action, std::ptr::null_mut());
            }
        }
    }

    pub fn end(code: i32) -> ! {
        unsafe { libc::_exit(code) }
    }

    pub fn take_output() -> File {
        unsafe {
            let output = libc::fcntl(1, libc::F_DUPFD_CLOEXEC, 3);
            let nowhere = libc::open(c"/dev/null".as_ptr(), libc::O_WRONLY);
            libc::dup2(nowhere, 1);
            libc::close(nowhere);
            File::from_raw_fd(output)
        }
    }

    /// Asks the system to run this thread in time for each block, as it does for its own audio threads.
    pub fn real_time(seconds: f64) {
        hurry(seconds);
        super::flush_denormals();
    }

    /// The same, for blocks that turn out to be shorter.
    #[allow(deprecated)] // what's suggested is one more dependency
    pub fn hurry(seconds: f64) {
        unsafe {
            let mut base: libc::mach_timebase_info = std::mem::zeroed();
            libc::mach_timebase_info(&mut base);
            let ticks = |s: f64| (s * 1e9 * base.denom as f64 / base.numer as f64) as u32;
            let mut policy = libc::thread_time_constraint_policy_data_t {
                period: ticks(seconds),
                computation: ticks(seconds * 0.5),
                constraint: ticks(seconds * 0.9),
                preemptible: 1,
            };
            libc::thread_policy_set(
                libc::pthread_mach_thread_np(libc::pthread_self()),
                libc::THREAD_TIME_CONSTRAINT_POLICY as u32,
                (&raw mut policy).cast(),
                libc::THREAD_TIME_CONSTRAINT_POLICY_COUNT,
            );
        }
    }
}

#[cfg(windows)]
mod system {
    use std::fs::File;
    use std::os::windows::io::FromRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::Console::{GetStdHandle, STD_OUTPUT_HANDLE, SetStdHandle};
    use windows::Win32::System::Diagnostics::Debug::*;
    use windows::Win32::System::Threading::*;
    use windows::core::w;

    unsafe extern "system" fn on_exception(_: *const EXCEPTION_POINTERS) -> i32 {
        super::crashed()
    }

    pub fn watch() {
        unsafe {
            SetErrorMode(SEM_FAILCRITICALERRORS | SEM_NOGPFAULTERRORBOX | SEM_NOOPENFILEERRORBOX);
            SetUnhandledExceptionFilter(Some(on_exception));
        }
    }

    pub fn end(code: i32) -> ! {
        let _ = unsafe { TerminateProcess(GetCurrentProcess(), code as u32) };
        std::process::abort()
    }

    pub fn take_output() -> File {
        unsafe {
            let output = GetStdHandle(STD_OUTPUT_HANDLE).unwrap_or_default();
            let _ = SetStdHandle(STD_OUTPUT_HANDLE, HANDLE::default());
            File::from_raw_handle(output.0)
        }
    }

    #[link(name = "avrt")]
    unsafe extern "system" {
        fn AvSetMmThreadCharacteristicsW(task: windows::core::PCWSTR, index: *mut u32) -> HANDLE;
    }

    /// Asks the system to run this thread before all that isn't audio.
    pub fn real_time(_: f64) {
        unsafe {
            let _ = AvSetMmThreadCharacteristicsW(w!("Pro Audio"), &mut 0);
        }
        super::flush_denormals();
    }

    /// It's first whatever the size of its blocks.
    pub fn hurry(_: f64) {}
}

/// Plugins expect this: numbers too small to hear would make them many times slower.
fn flush_denormals() {
    unsafe {
        #[cfg(target_arch = "aarch64")]
        {
            let mut mode: u64;
            std::arch::asm!("mrs {}, fpcr", out(reg) mode);
            mode |= 1 << 24;
            std::arch::asm!("msr fpcr, {}", in(reg) mode);
        }
        #[cfg(target_arch = "x86_64")]
        {
            let mut mode = 0u32;
            std::arch::asm!("stmxcsr [{}]", in(reg) &mut mode);
            mode |= 0x8040;
            std::arch::asm!("ldmxcsr [{}]", in(reg) &mode);
        }
    }
}
