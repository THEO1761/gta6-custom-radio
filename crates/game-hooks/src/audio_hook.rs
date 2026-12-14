//! Lock-free 48 kHz stereo PCM injection into RAGE `audMixerSubmix` via `minhook`.

use core::cell::UnsafeCell;
use core::ffi::c_void;
use core::fmt;
use core::sync::atomic::{
    AtomicBool, AtomicI16, AtomicI8, AtomicU64, AtomicU8, AtomicUsize, Ordering,
};

use minhook::MinHook;
use radio_core::decoder::AudioConsumer;

use crate::sigscan::{
    find_unique_in_spans, is_readable_range, is_writable_range, text_readable_spans,
    MappedGameModule, Signature,
};

const SUBMIX_SLOT_COUNT: usize = 8;
const MIX_FRAME_SAMPLES: usize = 256;
const PCM_I16_SCALE: f32 = 1.0 / 32768.0;

const SUBMIX_MIX_BUF_PTRS_OFFSET: usize = 0x670;
const SUBMIX_NUM_CHANNELS_OFFSET: usize = 0x7D0;
const SUBMIX_ID_OFFSET: usize = 0x7D4;
const SUBMIX_SILENT_FRAME_COUNT_OFFSET: usize = 0x7F0;
const SUBMIX_HAS_MIX_BUFFERS_OFFSET: usize = 0x802;
const SUBMIX_IS_SILENT_OFFSET: usize = 0x80A;
const SUBMIX_HAS_INPUT_SOURCES_OFFSET: usize = 0x80C;
const SUBMIX_STRUCT_MIN_SIZE: usize = 0x820;

/// Verified clean-room `.text` signature for `audMixerSubmix::Mix` (`0x04E59680` in v1.0.2.1).
pub const SIG_SUBMIX_MIX: Signature = Signature {
    bytes: &[
        0x56, 0x57, 0x48, 0x83, 0xEC, 0x28, 0x80, 0xB9, 0x0C, 0x08, 0x00, 0x00, 0x00, 0x48, 0x89,
        0xCE,
    ],
    mask: b"xxxxxxxxxxxxxxxx",
    known_rva_v1021: 0x04E5_9680,
};

/// Verified clean-room `.text` signature for `audMixerSubmix::MixSubmixOutputs` (`0x04E59960` in v1.0.2.1).
pub const SIG_MIX_SUBMIX_OUTPUTS: Signature = Signature {
    bytes: &[
        0x56, 0x57, 0x53, 0x48, 0x81, 0xEC, 0xA0, 0x00, 0x00, 0x00, 0x48, 0x8B, 0xB1, 0xB0, 0x07,
        0x00, 0x00, 0x48, 0x85, 0xF6, 0x75, 0x0B, 0x48, 0x81,
    ],
    mask: b"xxxxxxxxxxxxxxxxxxxxxxxx",
    known_rva_v1021: 0x04E5_9960,
};

/// Verified clean-room `.text` signature for `audMixerSubmix::AllocMixBuffers` (`0x0180E770` in v1.0.2.1).
pub const SIG_ALLOC_SUBMIX_BUFFERS: Signature = Signature {
    bytes: &[
        0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x20, 0x83, 0xB9, 0xD0, 0x07, 0x00, 0x00, 0x00, 0x74,
        0x40,
    ],
    mask: b"xxxxxxxxxxxxxxxx",
    known_rva_v1021: 0x0180_E770,
};

/// Errors returned while scanning or installing the RAGE audio submix hooks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HookError {
    SignatureMismatch(String),
    DetourFailed(String),
}

impl fmt::Display for HookError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SignatureMismatch(msg) => write!(f, "audio signature mismatch: {msg}"),
            Self::DetourFailed(msg) => write!(f, "audio detour installation failed: {msg}"),
        }
    }
}

impl std::error::Error for HookError {}

type SubmixMethodFn = unsafe extern "system" fn(*mut u8, usize, usize, usize) -> usize;
type AllocBuffersFn = unsafe extern "system" fn(*mut u8);

struct AudioConsumersCell(UnsafeCell<[Option<AudioConsumer>; 2]>);

// SAFETY: Access is serialized by `CONSUMERS_READY`, installing BEFORE `MinHook::enable_hook`,
// disabling hooks BEFORE teardown, and non-blocking `AUDIO_IN_FLIGHT` CAS on the audio thread.
unsafe impl Sync for AudioConsumersCell {}

static RADIO_M_IDS: [AtomicI16; SUBMIX_SLOT_COUNT] =
    [const { AtomicI16::new(-1) }; SUBMIX_SLOT_COUNT];
static RADIO_S_IDS: [AtomicI16; SUBMIX_SLOT_COUNT] =
    [const { AtomicI16::new(-1) }; SUBMIX_SLOT_COUNT];
static HW_SLOT_TO_CUSTOM: [AtomicI8; SUBMIX_SLOT_COUNT] =
    [const { AtomicI8::new(-1) }; SUBMIX_SLOT_COUNT];
static ACTIVE_HW_COUNT: AtomicU8 = AtomicU8::new(0);
static INJECTED_FRAMES: AtomicU64 = AtomicU64::new(0);

static ORIG_SUBMIX_MIX: AtomicUsize = AtomicUsize::new(0);
static ORIG_MIX_SUBMIX_OUTPUTS: AtomicUsize = AtomicUsize::new(0);
static FN_ALLOC_SUBMIX_BUFFERS: AtomicUsize = AtomicUsize::new(0);

static HOOK_INSTALLED: AtomicBool = AtomicBool::new(false);
static CONSUMERS_READY: AtomicBool = AtomicBool::new(false);
static INJECT_AFTER_ORIG: AtomicBool = AtomicBool::new(false);
static DETOUR_IN_FLIGHT: AtomicUsize = AtomicUsize::new(0);
static AUDIO_SLOT_LOCK: AtomicBool = AtomicBool::new(false);
static CONSUMERS: AudioConsumersCell = AudioConsumersCell(UnsafeCell::new([None, None]));

struct InFlightGuard;

impl InFlightGuard {
    #[inline]
    fn enter() -> Self {
        DETOUR_IN_FLIGHT.fetch_add(1, Ordering::AcqRel);
        Self
    }
}

impl Drop for InFlightGuard {
    #[inline]
    fn drop(&mut self) {
        DETOUR_IN_FLIGHT.fetch_sub(1, Ordering::Release);
    }
}

struct ConsumerLockGuard;

impl ConsumerLockGuard {
    #[inline]
    fn try_acquire() -> Option<Self> {
        AUDIO_SLOT_LOCK
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_ok()
            .then_some(Self)
    }
}

impl Drop for ConsumerLockGuard {
    #[inline]
    fn drop(&mut self) {
        AUDIO_SLOT_LOCK.store(false, Ordering::Release);
    }
}

/// Returns `true` iff two 256-sample `f32` planar channel buffers are separated by at least
/// `256 * size_of::<f32>()` (`1024`) bytes so creating dual `&mut [f32; 256]` slices cannot alias.
#[inline]
pub fn are_planar_buffers_disjoint(ptr0: *const f32, ptr1: *const f32) -> bool {
    (ptr0 as usize).abs_diff(ptr1 as usize) >= MIX_FRAME_SAMPLES * core::mem::size_of::<f32>()
}

/// Lock-free, zero-allocation PCM mixing helper called from the audio thread or offline tests.
///
/// Returns `false` (leaving `out_left`/`out_right` untouched for transparent passthrough) when
/// `custom_slot` is `None`, out of range (`>= 2`), or has no bound `AudioConsumer`.
pub fn mix_or_passthrough(
    custom_slot: Option<usize>,
    consumers: &mut [Option<AudioConsumer>; 2],
    out_left: &mut [f32; MIX_FRAME_SAMPLES],
    out_right: &mut [f32; MIX_FRAME_SAMPLES],
) -> bool {
    let Some(slot) = custom_slot else {
        return false;
    };
    let Some(Some(consumer)) = consumers.get_mut(slot) else {
        return false;
    };

    let mut buf = [0i16; MIX_FRAME_SAMPLES * 2];
    let _read = consumer.read_pcm_i16_stereo(&mut buf);
    for i in 0..MIX_FRAME_SAMPLES {
        out_left[i] = f32::from(buf[i * 2]) * PCM_I16_SCALE;
        out_right[i] = f32::from(buf[i * 2 + 1]) * PCM_I16_SCALE;
    }
    true
}

/// Active RAII handle owning installed `minhook` detours on RAGE `audMixerSubmix`.
#[derive(Debug)]
pub struct RadioAudioHook {
    submix_mix_target: usize,
    mix_outputs_target: usize,
}

impl RadioAudioHook {
    /// Uniquely scans audio signatures in `.text`, stores `AudioConsumer`s in lock-free audio-thread
    /// slots before enabling hooks, and installs `minhook` detours on `Mix` + `MixSubmixOutputs`.
    pub fn install(
        module: &MappedGameModule,
        submix_slots: &[(usize, i16, i16, i16, i16)],
        consumers: [Option<AudioConsumer>; 2],
    ) -> Result<Self, HookError> {
        let spans = text_readable_spans(module).map_err(HookError::SignatureMismatch)?;

        let m_mix = find_unique_in_spans(&spans, module.base, &SIG_SUBMIX_MIX, "SIG_SUBMIX_MIX")
            .map_err(HookError::SignatureMismatch)?;
        let (inject_rva, inject_after_orig) = match find_unique_in_spans(
            &spans,
            module.base,
            &SIG_MIX_SUBMIX_OUTPUTS,
            "SIG_MIX_SUBMIX_OUTPUTS",
        ) {
            Ok(m_outputs) => (m_outputs.rva as usize, false),
            Err(outputs_err) => {
                if let Some(dsp_rva) = resolve_process_dsp_from_mix(module, m_mix.rva as usize) {
                    (dsp_rva, true)
                } else {
                    return Err(HookError::SignatureMismatch(outputs_err));
                }
            }
        };
        let m_alloc = find_unique_in_spans(
            &spans,
            module.base,
            &SIG_ALLOC_SUBMIX_BUFFERS,
            "SIG_ALLOC_SUBMIX_BUFFERS",
        )
        .map_err(HookError::SignatureMismatch)?;

        if HOOK_INSTALLED
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Err(HookError::DetourFailed(
                "audio hook is already installed".to_owned(),
            ));
        }

        let Some(submix_mix_target) = module.base.checked_add(m_mix.rva as usize) else {
            HOOK_INSTALLED.store(false, Ordering::Release);
            return Err(HookError::SignatureMismatch(
                "SIG_SUBMIX_MIX address overflow".to_owned(),
            ));
        };
        let Some(mix_outputs_target) = module.base.checked_add(inject_rva) else {
            HOOK_INSTALLED.store(false, Ordering::Release);
            return Err(HookError::SignatureMismatch(
                "SIG_MIX_SUBMIX_OUTPUTS address overflow".to_owned(),
            ));
        };
        let Some(alloc_buffers_addr) = module.base.checked_add(m_alloc.rva as usize) else {
            HOOK_INSTALLED.store(false, Ordering::Release);
            return Err(HookError::SignatureMismatch(
                "SIG_ALLOC_SUBMIX_BUFFERS address overflow".to_owned(),
            ));
        };

        for idx in 0..SUBMIX_SLOT_COUNT {
            RADIO_M_IDS[idx].store(-1, Ordering::Release);
            RADIO_S_IDS[idx].store(-1, Ordering::Release);
            HW_SLOT_TO_CUSTOM[idx].store(-1, Ordering::Release);
        }
        for &(slot, _dj, _dsp, radio_m, radio_s) in submix_slots {
            if slot < SUBMIX_SLOT_COUNT {
                RADIO_M_IDS[slot].store(radio_m, Ordering::Release);
                RADIO_S_IDS[slot].store(radio_s, Ordering::Release);
            }
        }
        ACTIVE_HW_COUNT.store(0, Ordering::Release);
        INJECTED_FRAMES.store(0, Ordering::Release);
        INJECT_AFTER_ORIG.store(inject_after_orig, Ordering::Release);
        FN_ALLOC_SUBMIX_BUFFERS.store(alloc_buffers_addr, Ordering::Release);

        // Install audio consumers BEFORE creating/enabling any detour hooks.
        // SAFETY: `HOOK_INSTALLED` CAS guarantees exclusive initialization before detours are enabled.
        unsafe {
            *CONSUMERS.0.get() = consumers;
        }
        CONSUMERS_READY.store(true, Ordering::Release);

        let orig_mix = match unsafe {
            MinHook::create_hook(
                submix_mix_target as *mut c_void,
                detour_submix_mix as *const () as *mut c_void,
            )
        } {
            Ok(ptr) => ptr as usize,
            Err(err) => {
                teardown_hooks(None, None);
                return Err(HookError::DetourFailed(format!(
                    "create_hook(Mix) failed: {err:?}"
                )));
            }
        };
        ORIG_SUBMIX_MIX.store(orig_mix, Ordering::Release);

        let orig_outputs = match unsafe {
            MinHook::create_hook(
                mix_outputs_target as *mut c_void,
                detour_mix_submix_outputs as *const () as *mut c_void,
            )
        } {
            Ok(ptr) => ptr as usize,
            Err(err) => {
                teardown_hooks(Some(submix_mix_target), None);
                return Err(HookError::DetourFailed(format!(
                    "create_hook(MixSubmixOutputs) failed: {err:?}"
                )));
            }
        };
        ORIG_MIX_SUBMIX_OUTPUTS.store(orig_outputs, Ordering::Release);

        if let Err(err) = unsafe { MinHook::enable_hook(submix_mix_target as *mut c_void) } {
            teardown_hooks(Some(submix_mix_target), Some(mix_outputs_target));
            return Err(HookError::DetourFailed(format!(
                "enable_hook(Mix) failed: {err:?}"
            )));
        }

        if let Err(err) = unsafe { MinHook::enable_hook(mix_outputs_target as *mut c_void) } {
            teardown_hooks(Some(submix_mix_target), Some(mix_outputs_target));
            return Err(HookError::DetourFailed(format!(
                "enable_hook(MixSubmixOutputs) failed: {err:?}"
            )));
        }

        Ok(Self {
            submix_mix_target,
            mix_outputs_target,
        })
    }

    /// Lock-free update mapping hardware radio slots (`0..8`) to custom slots (`Some(0|1)` or `None`).
    pub fn update_hw_slot_mapping(&self, mapping: [Option<usize>; SUBMIX_SLOT_COUNT]) {
        let mut active_count = 0u8;
        for (hw_slot, entry) in mapping.iter().enumerate() {
            let encoded = match entry {
                Some(idx) if *idx < 2 => {
                    active_count = active_count.saturating_add(1);
                    *idx as i8
                }
                _ => -1,
            };
            HW_SLOT_TO_CUSTOM[hw_slot].store(encoded, Ordering::Release);
        }
        ACTIVE_HW_COUNT.store(active_count, Ordering::Release);
    }

    /// Total 256-sample stereo audio frames injected since hook installation.
    pub fn injected_frame_count(&self) -> u64 {
        INJECTED_FRAMES.load(Ordering::Acquire)
    }
}

impl Drop for RadioAudioHook {
    fn drop(&mut self) {
        teardown_hooks(Some(self.submix_mix_target), Some(self.mix_outputs_target));
    }
}

fn teardown_hooks(submix_mix_target: Option<usize>, mix_outputs_target: Option<usize>) {
    CONSUMERS_READY.store(false, Ordering::Release);
    ACTIVE_HW_COUNT.store(0, Ordering::Release);
    for idx in 0..SUBMIX_SLOT_COUNT {
        HW_SLOT_TO_CUSTOM[idx].store(-1, Ordering::Release);
        RADIO_M_IDS[idx].store(-1, Ordering::Release);
        RADIO_S_IDS[idx].store(-1, Ordering::Release);
    }

    if let Some(target) = mix_outputs_target {
        unsafe {
            let _ = MinHook::disable_hook(target as *mut c_void);
        }
    }
    if let Some(target) = submix_mix_target {
        unsafe {
            let _ = MinHook::disable_hook(target as *mut c_void);
        }
    }

    for _ in 0..1000 {
        if DETOUR_IN_FLIGHT.load(Ordering::Acquire) == 0 {
            break;
        }
        core::hint::spin_loop();
    }
    for _ in 0..100 {
        if DETOUR_IN_FLIGHT.load(Ordering::Acquire) == 0 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
    }

    if DETOUR_IN_FLIGHT.load(Ordering::Acquire) == 0 && !AUDIO_SLOT_LOCK.load(Ordering::Acquire) {
        if let Some(target) = mix_outputs_target {
            unsafe {
                let _ = MinHook::remove_hook(target as *mut c_void);
            }
        }
        if let Some(target) = submix_mix_target {
            unsafe {
                let _ = MinHook::remove_hook(target as *mut c_void);
            }
        }
        ORIG_SUBMIX_MIX.store(0, Ordering::Release);
        ORIG_MIX_SUBMIX_OUTPUTS.store(0, Ordering::Release);
        FN_ALLOC_SUBMIX_BUFFERS.store(0, Ordering::Release);

        // SAFETY: Hooks are disabled, `DETOUR_IN_FLIGHT == 0`, `CONSUMERS_READY == false`,
        // and `AUDIO_SLOT_LOCK == false`, so no audio thread can read `CONSUMERS` or trampolines.
        unsafe {
            *CONSUMERS.0.get() = [None, None];
        }
        HOOK_INSTALLED.store(false, Ordering::Release);
    }
}

#[inline]
fn find_active_custom_for_submix(
    table: &[AtomicI16; SUBMIX_SLOT_COUNT],
    submix_id: u32,
) -> Option<usize> {
    let id = i16::try_from(submix_id).ok()?;
    if id < 0 {
        return None;
    }
    for hw_slot in 0..SUBMIX_SLOT_COUNT {
        let custom = HW_SLOT_TO_CUSTOM[hw_slot].load(Ordering::Acquire);
        if custom >= 0 && table[hw_slot].load(Ordering::Acquire) == id {
            return Some(custom as usize);
        }
    }
    None
}

#[inline]
fn is_valid_audio_buffer(ptr: *mut f32) -> bool {
    let addr = ptr as usize;
    addr >= 0x1_0000
        && addr.is_multiple_of(core::mem::align_of::<f32>())
        && is_writable_range(addr, MIX_FRAME_SAMPLES * core::mem::size_of::<f32>())
}

unsafe extern "system" fn detour_submix_mix(
    submix: *mut u8,
    a2: usize,
    a3: usize,
    a4: usize,
) -> usize {
    let _in_flight = InFlightGuard::enter();
    if ACTIVE_HW_COUNT.load(Ordering::Acquire) != 0
        && is_readable_range(submix as usize, SUBMIX_STRUCT_MIN_SIZE)
    {
        // SAFETY: `is_readable_range` verified `[submix, submix + 0x820)` is committed readable memory.
        let submix_id =
            unsafe { core::ptr::read_unaligned(submix.add(SUBMIX_ID_OFFSET) as *const u32) };
        if find_active_custom_for_submix(&RADIO_S_IDS, submix_id).is_some()
            && is_writable_range(submix as usize, SUBMIX_STRUCT_MIN_SIZE)
        {
            // SAFETY: `is_writable_range` verified `[submix, submix + 0x820)` is writable.
            unsafe {
                core::ptr::write_unaligned(
                    submix.add(SUBMIX_SILENT_FRAME_COUNT_OFFSET) as *mut u32,
                    0,
                );
                core::ptr::write_unaligned(submix.add(SUBMIX_IS_SILENT_OFFSET), 0);
                core::ptr::write_unaligned(submix.add(SUBMIX_HAS_INPUT_SOURCES_OFFSET), 1);

                let ptr0 = core::ptr::read_unaligned(
                    submix.add(SUBMIX_MIX_BUF_PTRS_OFFSET) as *const *mut f32
                );
                let ptr1 = core::ptr::read_unaligned(
                    submix.add(SUBMIX_MIX_BUF_PTRS_OFFSET + 8) as *const *mut f32
                );
                let has_bufs = core::ptr::read_unaligned(submix.add(SUBMIX_HAS_MIX_BUFFERS_OFFSET));

                if ptr0.is_null() || ptr1.is_null() || has_bufs == 0 {
                    let alloc_addr = FN_ALLOC_SUBMIX_BUFFERS.load(Ordering::Acquire);
                    if alloc_addr != 0 {
                        let alloc_fn: AllocBuffersFn = core::mem::transmute(alloc_addr);
                        alloc_fn(submix);
                    }
                    let post_ptr0 = core::ptr::read_unaligned(
                        submix.add(SUBMIX_MIX_BUF_PTRS_OFFSET) as *const *mut f32,
                    );
                    let post_ptr1 = core::ptr::read_unaligned(
                        submix.add(SUBMIX_MIX_BUF_PTRS_OFFSET + 8) as *const *mut f32,
                    );
                    if !post_ptr0.is_null() && !post_ptr1.is_null() {
                        core::ptr::write_unaligned(submix.add(SUBMIX_HAS_MIX_BUFFERS_OFFSET), 1);
                    }
                }
            }
        }
    }

    let orig_addr = ORIG_SUBMIX_MIX.load(Ordering::Acquire);
    if orig_addr == 0 {
        return 0;
    }
    // SAFETY: `orig_addr` is the valid MinHook trampoline for `audMixerSubmix::Mix`.
    let orig: SubmixMethodFn = unsafe { core::mem::transmute(orig_addr) };
    unsafe { orig(submix, a2, a3, a4) }
}

fn resolve_process_dsp_from_mix(module: &MappedGameModule, mix_rva: usize) -> Option<usize> {
    // Inside `audMixerSubmix::Mix` (`0x04E59680`), offset `+0x77` is:
    // `48 89 F1 E8 <rel32>` (`mov rcx, rsi; call audMixerSubmix::ProcessDSP`).
    let call_site_rva = mix_rva.checked_add(0x77)?;
    let call_site_addr = module.base.checked_add(call_site_rva)?;
    if !is_readable_range(call_site_addr, 8) {
        return None;
    }
    // SAFETY: `is_readable_range` verified 8 bytes at `call_site_addr`.
    let insn = unsafe { core::slice::from_raw_parts(call_site_addr as *const u8, 8) };
    if insn[..4] != [0x48, 0x89, 0xF1, 0xE8] {
        return None;
    }
    let rel = i32::from_le_bytes([insn[4], insn[5], insn[6], insn[7]]);
    let next_rva = call_site_rva.checked_add(8)?;
    let dsp_rva = next_rva.checked_add_signed(rel as isize)?;
    let dsp_addr = module.base.checked_add(dsp_rva)?;
    if !is_readable_range(dsp_addr, 16) {
        return None;
    }
    Some(dsp_rva)
}

#[inline]
unsafe fn inject_custom_audio_if_active(submix: *mut u8) {
    if ACTIVE_HW_COUNT.load(Ordering::Acquire) == 0
        || !is_readable_range(submix as usize, SUBMIX_STRUCT_MIN_SIZE)
    {
        return;
    }
    // SAFETY: `is_readable_range` verified `[submix, submix + 0x820)` is readable.
    let submix_id =
        unsafe { core::ptr::read_unaligned(submix.add(SUBMIX_ID_OFFSET) as *const u32) };
    if find_active_custom_for_submix(&RADIO_M_IDS, submix_id).is_some() {
        let has_bufs =
            unsafe { core::ptr::read_unaligned(submix.add(SUBMIX_HAS_MIX_BUFFERS_OFFSET)) };
        let ptr0 = unsafe {
            core::ptr::read_unaligned(submix.add(SUBMIX_MIX_BUF_PTRS_OFFSET) as *const *mut f32)
        };
        if has_bufs != 0 && is_valid_audio_buffer(ptr0) {
            // SAFETY: `is_valid_audio_buffer` verified non-null, aligned, writable `[f32; 256]`.
            let mono = unsafe { &mut *(ptr0 as *mut [f32; MIX_FRAME_SAMPLES]) };
            mono.fill(0.0);
        }
    } else if let Some(custom_slot) = find_active_custom_for_submix(&RADIO_S_IDS, submix_id) {
        let num_channels = unsafe {
            core::ptr::read_unaligned(submix.add(SUBMIX_NUM_CHANNELS_OFFSET) as *const u32)
        };
        let ptr0 = unsafe {
            core::ptr::read_unaligned(submix.add(SUBMIX_MIX_BUF_PTRS_OFFSET) as *const *mut f32)
        };
        let ptr1 = unsafe {
            core::ptr::read_unaligned(submix.add(SUBMIX_MIX_BUF_PTRS_OFFSET + 8) as *const *mut f32)
        };
        if num_channels >= 2
            && are_planar_buffers_disjoint(ptr0, ptr1)
            && is_valid_audio_buffer(ptr0)
            && is_valid_audio_buffer(ptr1)
        {
            if let Some(_consumer_lock) = ConsumerLockGuard::try_acquire() {
                if CONSUMERS_READY.load(Ordering::Acquire) {
                    // SAFETY: `_in_flight` is held, `_consumer_lock` guarantees exclusive
                    // access without locks/allocs, `CONSUMERS_READY` is verified while held,
                    // and `are_planar_buffers_disjoint` guarantees non-aliasing `[f32; 256]`.
                    let consumers = unsafe { &mut *CONSUMERS.0.get() };
                    let left = unsafe { &mut *(ptr0 as *mut [f32; MIX_FRAME_SAMPLES]) };
                    let right = unsafe { &mut *(ptr1 as *mut [f32; MIX_FRAME_SAMPLES]) };
                    if mix_or_passthrough(Some(custom_slot), consumers, left, right) {
                        INJECTED_FRAMES.fetch_add(1, Ordering::Relaxed);
                        if is_writable_range(submix as usize, SUBMIX_STRUCT_MIN_SIZE) {
                            unsafe {
                                core::ptr::write_unaligned(
                                    submix.add(SUBMIX_SILENT_FRAME_COUNT_OFFSET) as *mut u32,
                                    0,
                                );
                                core::ptr::write_unaligned(submix.add(SUBMIX_IS_SILENT_OFFSET), 0);
                            }
                        }
                    }
                }
            }
        }
    }
}

unsafe extern "system" fn detour_mix_submix_outputs(
    submix: *mut u8,
    a2: usize,
    a3: usize,
    a4: usize,
) -> usize {
    let _in_flight = InFlightGuard::enter();
    let after_orig = INJECT_AFTER_ORIG.load(Ordering::Acquire);
    if !after_orig {
        unsafe { inject_custom_audio_if_active(submix) };
    }

    let orig_addr = ORIG_MIX_SUBMIX_OUTPUTS.load(Ordering::Acquire);
    let ret = if orig_addr == 0 {
        0
    } else {
        // SAFETY: `orig_addr` is the valid MinHook trampoline for the hooked submix method.
        let orig: SubmixMethodFn = unsafe { core::mem::transmute(orig_addr) };
        unsafe { orig(submix, a2, a3, a4) }
    };

    if after_orig {
        unsafe { inject_custom_audio_if_active(submix) };
    }
    ret
}
