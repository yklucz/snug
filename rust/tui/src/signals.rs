use std::io;
use std::mem::MaybeUninit;
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{Mutex, MutexGuard};

static TERMINAL_SESSION: Mutex<()> = Mutex::new(());
static PENDING: AtomicI32 = AtomicI32::new(0);
const WATCHED: [libc::c_int; 4] = [libc::SIGINT, libc::SIGTERM, libc::SIGHUP, libc::SIGQUIT];

extern "C" fn receive(signal: libc::c_int) {
    // Setting a native-width atomic keeps the handler safe when it interrupts I/O.
    let _ = PENDING.compare_exchange(0, signal, Ordering::Relaxed, Ordering::Relaxed);
}

pub(crate) fn pending() -> Option<libc::c_int> {
    match PENDING.swap(0, Ordering::Relaxed) {
        0 => None,
        signal => Some(signal),
    }
}

#[derive(Debug)]
pub(crate) struct Terminated(pub u8);

impl std::fmt::Display for Terminated {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "terminated by signal {}", self.0)
    }
}

impl std::error::Error for Terminated {}

pub(crate) struct SignalScope {
    _session: MutexGuard<'static, ()>,
    previous: Vec<(libc::c_int, libc::sigaction)>,
}

impl SignalScope {
    pub fn enter() -> io::Result<Self> {
        let mut guard = Self {
            _session: TERMINAL_SESSION
                .try_lock()
                .map_err(|_| io::Error::other("another terminal session is active"))?,
            previous: Vec::with_capacity(WATCHED.len()),
        };
        PENDING.store(0, Ordering::Relaxed);
        for signal in WATCHED {
            let mut prior = MaybeUninit::<libc::sigaction>::uninit();
            // SAFETY: A null new action queries the current disposition into the writable buffer.
            if unsafe { libc::sigaction(signal, std::ptr::null(), prior.as_mut_ptr()) } != 0 {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: sigaction succeeded and initialized the previous disposition.
            let prior = unsafe { prior.assume_init() };
            if prior.sa_sigaction == libc::SIG_IGN {
                continue;
            }
            // SAFETY: The C structure accepts zeroed fields before setting the handler and mask.
            let mut action = unsafe { MaybeUninit::<libc::sigaction>::zeroed().assume_init() };
            action.sa_sigaction = receive as *const () as libc::sighandler_t;
            // SAFETY: The mask and action are valid and borrowed for the duration of each call.
            if unsafe { libc::sigemptyset(&mut action.sa_mask) } != 0
                || unsafe { libc::sigaction(signal, &action, std::ptr::null_mut()) } != 0
            {
                return Err(io::Error::last_os_error());
            }
            guard.previous.push((signal, prior));
        }
        Ok(guard)
    }
}

impl Drop for SignalScope {
    fn drop(&mut self) {
        for (signal, prior) in self.previous.iter().rev() {
            // SAFETY: Restore the disposition captured from the same signal.
            unsafe { libc::sigaction(*signal, prior, std::ptr::null_mut()) };
        }
        PENDING.store(0, Ordering::Relaxed);
    }
}
