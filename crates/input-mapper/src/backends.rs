//! XInput gamepad and Win32 keyboard polling backends running on a ~100 Hz thread.

use std::ffi::c_void;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{FreeLibrary, HMODULE};
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows_sys::Win32::System::Threading::GetCurrentProcessId;

use crate::bindings::{pad_bits, InputBindings, RadioAction, BINDABLE_VKS};
use crate::state_machine::ChordDetector;

const POLL_INTERVAL: Duration = Duration::from_millis(10);
const TRIGGER_THRESHOLD: u8 = 128;
const XINPUT_MAX_USERS: u32 = 4;
const ERROR_SUCCESS: u32 = 0;

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct XInputGamepad {
    w_buttons: u16,
    b_left_trigger: u8,
    b_right_trigger: u8,
    s_thumb_lx: i16,
    s_thumb_ly: i16,
    s_thumb_rx: i16,
    s_thumb_ry: i16,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct XInputState {
    dw_packet_number: u32,
    gamepad: XInputGamepad,
}

type XInputGetStateFn =
    unsafe extern "system" fn(dw_user_index: u32, p_state: *mut XInputState) -> u32;

struct XInputLoader {
    module: HMODULE,
    get_state: Option<XInputGetStateFn>,
}

impl XInputLoader {
    fn load() -> Self {
        for dll in ["xinput1_4.dll", "xinput9_1_0.dll"] {
            let wide: Vec<u16> = dll.encode_utf16().chain(std::iter::once(0)).collect();
            let module = unsafe { LoadLibraryW(wide.as_ptr()) };
            if module.is_null() {
                continue;
            }
            let proc = unsafe { GetProcAddress(module, c"XInputGetState".as_ptr().cast()) };
            if let Some(addr) = proc {
                let get_state: XInputGetStateFn = unsafe {
                    std::mem::transmute::<*const c_void, XInputGetStateFn>(addr as *const c_void)
                };
                return Self {
                    module,
                    get_state: Some(get_state),
                };
            }
            unsafe {
                FreeLibrary(module);
            }
        }
        Self {
            module: null_mut(),
            get_state: None,
        }
    }

    fn poll_pad_mask(&self) -> u16 {
        self.poll_pad_state().0
    }

    fn poll_pad_state(&self) -> (u16, usize) {
        let Some(get_state) = self.get_state else {
            return (0, 0);
        };

        let mut combined = 0u16;
        let mut connected = 0usize;
        for user in 0..XINPUT_MAX_USERS {
            let mut state = XInputState::default();
            if unsafe { get_state(user, &mut state) } == ERROR_SUCCESS {
                connected += 1;
                let mut mask = state.gamepad.w_buttons & !(pad_bits::LT | pad_bits::RT);
                if state.gamepad.b_left_trigger >= TRIGGER_THRESHOLD {
                    mask |= pad_bits::LT;
                }
                if state.gamepad.b_right_trigger >= TRIGGER_THRESHOLD {
                    mask |= pad_bits::RT;
                }
                combined |= mask;
            }
        }
        (combined, connected)
    }
}

type GetForegroundWindowFn = unsafe extern "system" fn() -> *mut c_void;
type GetWindowThreadProcessIdFn =
    unsafe extern "system" fn(hwnd: *mut c_void, lpdw_process_id: *mut u32) -> u32;
type GetAsyncKeyStateFn = unsafe extern "system" fn(v_key: i32) -> i16;

/// Dynamically loads `user32.dll` at runtime so `proxy_libhttpclient.dll` has zero static
/// `user32.dll` imports (preventing missing-import traps when manual-mapped as a title DLL).
struct User32Loader {
    module: HMODULE,
    get_foreground_window: Option<GetForegroundWindowFn>,
    get_window_thread_process_id: Option<GetWindowThreadProcessIdFn>,
    get_async_key_state: Option<GetAsyncKeyStateFn>,
}

impl User32Loader {
    fn load() -> Self {
        let wide: Vec<u16> = "user32.dll\0".encode_utf16().collect();
        let module = unsafe { LoadLibraryW(wide.as_ptr()) };
        if module.is_null() {
            return Self {
                module: null_mut(),
                get_foreground_window: None,
                get_window_thread_process_id: None,
                get_async_key_state: None,
            };
        }

        let fg = unsafe { GetProcAddress(module, c"GetForegroundWindow".as_ptr().cast()) }.map(
            |addr| unsafe {
                std::mem::transmute::<*const c_void, GetForegroundWindowFn>(addr as *const c_void)
            },
        );
        let pid = unsafe { GetProcAddress(module, c"GetWindowThreadProcessId".as_ptr().cast()) }
            .map(|addr| unsafe {
                std::mem::transmute::<*const c_void, GetWindowThreadProcessIdFn>(
                    addr as *const c_void,
                )
            });
        let key = unsafe { GetProcAddress(module, c"GetAsyncKeyState".as_ptr().cast()) }.map(
            |addr| unsafe {
                std::mem::transmute::<*const c_void, GetAsyncKeyStateFn>(addr as *const c_void)
            },
        );

        Self {
            module,
            get_foreground_window: fg,
            get_window_thread_process_id: pid,
            get_async_key_state: key,
        }
    }

    fn is_current_process_focused(&self) -> bool {
        let (Some(get_fg), Some(get_pid)) = (
            self.get_foreground_window,
            self.get_window_thread_process_id,
        ) else {
            return false;
        };
        let hwnd = unsafe { get_fg() };
        if hwnd.is_null() {
            return false;
        }
        let mut fg_pid = 0u32;
        unsafe { get_pid(hwnd, &mut fg_pid) };
        fg_pid != 0 && fg_pid == unsafe { GetCurrentProcessId() }
    }

    fn poll_pressed_vks(&self, tracked_vks: &[u16], out: &mut Vec<u16>) {
        out.clear();
        let Some(get_key) = self.get_async_key_state else {
            return;
        };
        for &vk in tracked_vks {
            if unsafe { get_key(i32::from(vk)) } < 0 {
                out.push(vk);
            }
        }
    }

    fn is_key_down(&self, vk: i32) -> bool {
        let Some(get_key) = self.get_async_key_state else {
            return false;
        };
        unsafe { get_key(vk) < 0 }
    }
}

impl Drop for User32Loader {
    fn drop(&mut self) {
        if !self.module.is_null() {
            unsafe {
                FreeLibrary(self.module);
            }
            self.module = null_mut();
        }
    }
}

/// Reusable on-demand poller for live press-to-bind gamepad & keyboard capture in desktop UIs.
pub struct LiveInputPoller {
    xinput: XInputLoader,
    user32: User32Loader,
}

impl Default for LiveInputPoller {
    fn default() -> Self {
        Self::new()
    }
}

impl LiveInputPoller {
    pub fn new() -> Self {
        Self {
            xinput: XInputLoader::load(),
            user32: User32Loader::load(),
        }
    }

    /// Returns `(combined_pad_bits, connected_xinput_controllers)` across slots `0..4`.
    pub fn poll_gamepad(&self) -> (u16, usize) {
        self.xinput.poll_pad_state()
    }

    /// Returns all currently pressed bindable Win32 virtual keys (excluding `Esc`).
    pub fn poll_keyboard_vks(&self) -> Vec<u16> {
        let mut out = Vec::new();
        self.user32.poll_pressed_vks(BINDABLE_VKS, &mut out);
        out
    }

    /// Returns `true` if `Esc` (`VK_ESCAPE`) is currently held (used to cancel capture).
    pub fn is_escape_pressed(&self) -> bool {
        const VK_ESCAPE: i32 = 0x1B;
        self.user32.is_key_down(VK_ESCAPE)
    }
}

impl Drop for XInputLoader {
    fn drop(&mut self) {
        if !self.module.is_null() {
            unsafe {
                FreeLibrary(self.module);
            }
            self.module = null_mut();
        }
    }
}

/// Controls whether keyboard polling is gated on the current process owning the foreground window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FocusPolicy {
    #[default]
    CurrentProcess,
    AlwaysFocused,
}

/// Background polling runner that feeds detected `RadioAction`s into an `mpsc::Sender`.
pub struct InputRunner {
    running: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl InputRunner {
    /// Spawns a lightweight ~100 Hz input polling thread until `running` becomes `false`,
    /// gating non-media keyboard shortcuts on current-process foreground focus.
    pub fn spawn(
        bindings: InputBindings,
        tx: Sender<RadioAction>,
        running: Arc<AtomicBool>,
    ) -> Self {
        Self::spawn_with_focus(bindings, tx, running, FocusPolicy::CurrentProcess)
    }

    /// Spawns a lightweight ~100 Hz input polling thread with an explicit [`FocusPolicy`].
    pub fn spawn_with_focus(
        bindings: InputBindings,
        tx: Sender<RadioAction>,
        running: Arc<AtomicBool>,
        focus_policy: FocusPolicy,
    ) -> Self {
        let thread_running = Arc::clone(&running);
        let tracked_vks = bindings.tracked_vks();

        let handle = thread::Builder::new()
            .name("input-mapper".to_owned())
            .spawn(move || {
                let xinput = XInputLoader::load();
                let user32 = User32Loader::load();
                let mut detector = ChordDetector::new(bindings);
                let mut pressed_vks = Vec::with_capacity(tracked_vks.len());
                let start = Instant::now();

                while thread_running.load(Ordering::Relaxed) {
                    let pad_mask = xinput.poll_pad_mask();
                    let focused = match focus_policy {
                        FocusPolicy::AlwaysFocused => true,
                        FocusPolicy::CurrentProcess => user32.is_current_process_focused(),
                    };
                    user32.poll_pressed_vks(&tracked_vks, &mut pressed_vks);
                    let now_ms = start.elapsed().as_millis() as u64;

                    if let Some(action) = detector.poll(pad_mask, &pressed_vks, focused, now_ms) {
                        if tx.send(action).is_err() {
                            break;
                        }
                    }

                    thread::sleep(POLL_INTERVAL);
                }
            })
            .expect("failed to spawn input-mapper thread");

        Self {
            running,
            handle: Some(handle),
        }
    }

    /// Signals the polling thread to exit and waits for it to join.
    pub fn stop(&mut self) {
        self.running.store(false, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for InputRunner {
    fn drop(&mut self) {
        self.stop();
    }
}
