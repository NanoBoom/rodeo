/// Controls temporary switching to an ASCII-capable input source while prefix
/// and navigation modes are active.
pub trait PrefixInputSource {
    /// Switch to an ASCII-capable input source. No-op if already ASCII or
    /// unsupported on the current platform.
    fn switch_to_ascii(&mut self);

    /// Restore the input source that was active before [`switch_to_ascii`].
    ///
    /// [`switch_to_ascii`]: Self::switch_to_ascii
    fn restore(&mut self);
}

/// No-op implementation used by default (including in tests) so callers never
/// touch the OS input source unless opted in.
#[derive(Debug, Default)]
pub struct NoopInputSource;

impl PrefixInputSource for NoopInputSource {
    fn switch_to_ascii(&mut self) {}

    fn restore(&mut self) {}
}

/// Production implementation backed by the platform input-source API.
#[derive(Default)]
pub struct SystemInputSource {
    restore: Option<platform::InputSourceRestore>,
}

impl PrefixInputSource for SystemInputSource {
    fn switch_to_ascii(&mut self) {
        if self.restore.is_none() {
            platform::pump_runloop();
            self.restore = platform::switch_to_ascii();
        }
    }

    fn restore(&mut self) {
        self.restore = None;
    }
}

#[cfg(not(target_os = "macos"))]
mod platform {
    pub(super) struct InputSourceRestore;

    pub(super) fn pump_runloop() {}

    pub(super) fn switch_to_ascii() -> Option<InputSourceRestore> {
        None
    }
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod platform {
    use std::ffi::{c_int, c_uchar, c_void};
    use std::ptr::NonNull;

    #[repr(C)]
    struct TisInputSource {
        _private: [u8; 0],
    }

    type TisInputSourceRef = *const TisInputSource;
    type CfTypeRef = *const c_void;
    type CfStringRef = *const c_void;
    type OsStatus = c_int;
    type Boolean = c_uchar;

    #[link(name = "Carbon", kind = "framework")]
    unsafe extern "C" {
        #[link_name = "kTISPropertyInputSourceID"]
        static TIS_PROPERTY_INPUT_SOURCE_ID: CfStringRef;

        #[link_name = "TISCopyCurrentKeyboardInputSource"]
        fn tis_copy_current_keyboard_input_source() -> TisInputSourceRef;

        #[link_name = "TISCopyCurrentASCIICapableKeyboardLayoutInputSource"]
        fn tis_copy_current_ascii_capable_keyboard_layout_input_source() -> TisInputSourceRef;

        #[link_name = "TISGetInputSourceProperty"]
        fn tis_get_input_source_property(
            input_source: TisInputSourceRef,
            property_key: CfStringRef,
        ) -> CfTypeRef;

        #[link_name = "TISSelectInputSource"]
        fn tis_select_input_source(input_source: TisInputSourceRef) -> OsStatus;
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        #[link_name = "CFRelease"]
        fn cf_release(value: CfTypeRef);

        #[link_name = "CFEqual"]
        fn cf_equal(left: CfTypeRef, right: CfTypeRef) -> Boolean;

        #[link_name = "kCFRunLoopDefaultMode"]
        static CF_RUN_LOOP_DEFAULT_MODE: CfStringRef;

        #[link_name = "CFRunLoopRunInMode"]
        fn cf_run_loop_run_in_mode(
            mode: CfStringRef,
            seconds: f64,
            return_after_source_handled: Boolean,
        ) -> c_int;
    }

    unsafe extern "C" {
        fn pthread_main_np() -> c_int;
    }

    fn on_main_thread() -> bool {
        // SAFETY: `pthread_main_np` is always safe to call.
        unsafe { pthread_main_np() != 0 }
    }

    /// Drain ready main-thread `CFRunLoop` sources without blocking so the
    /// process receives `kTISNotifySelectedKeyboardInputSourceChanged` before
    /// reading the current input source.
    pub(super) fn pump_runloop() {
        if !on_main_thread() {
            tracing::debug!("skipping input source runloop pump off main thread");
            return;
        }
        // SAFETY: running on the main thread; a 0-second timeout returns
        // immediately after draining ready sources, and `CF_RUN_LOOP_DEFAULT_MODE`
        // is a framework-owned constant.
        unsafe {
            let _ = cf_run_loop_run_in_mode(CF_RUN_LOOP_DEFAULT_MODE, 0.0, 0);
        }
    }

    #[derive(Debug)]
    struct RetainedInputSource(NonNull<TisInputSource>);

    impl RetainedInputSource {
        /// Takes ownership of a retained reference returned by a TIS `Copy` function.
        unsafe fn from_copy(raw: TisInputSourceRef) -> Option<Self> {
            NonNull::new(raw.cast_mut()).map(Self)
        }

        fn select(&self) -> OsStatus {
            // SAFETY: this wrapper keeps the retained input source alive for the call.
            unsafe { tis_select_input_source(self.0.as_ptr()) }
        }

        fn has_same_id(&self, other: &Self) -> bool {
            // SAFETY: TIS property values remain valid while their input sources are
            // alive; both wrappers outlive this comparison.
            unsafe {
                let left =
                    tis_get_input_source_property(self.0.as_ptr(), TIS_PROPERTY_INPUT_SOURCE_ID);
                let right =
                    tis_get_input_source_property(other.0.as_ptr(), TIS_PROPERTY_INPUT_SOURCE_ID);
                !left.is_null() && !right.is_null() && cf_equal(left, right) != 0
            }
        }
    }

    impl Drop for RetainedInputSource {
        fn drop(&mut self) {
            // SAFETY: `from_copy` gives this wrapper ownership of one retain.
            unsafe { cf_release(self.0.as_ptr().cast()) }
        }
    }

    #[derive(Debug)]
    pub(super) struct InputSourceRestore {
        previous: RetainedInputSource,
    }

    impl Drop for InputSourceRestore {
        fn drop(&mut self) {
            if !on_main_thread() {
                tracing::debug!("skipping input source restore off main thread");
                return;
            }
            let status = self.previous.select();
            if status != 0 {
                tracing::debug!(
                    status,
                    "failed to restore host input source after prefix mode"
                );
            }
        }
    }

    pub(super) fn switch_to_ascii() -> Option<InputSourceRestore> {
        if !on_main_thread() {
            tracing::debug!("skipping input source switch off main thread");
            return None;
        }
        // SAFETY: both Carbon `Copy` functions transfer one retain to the caller.
        let current =
            unsafe { RetainedInputSource::from_copy(tis_copy_current_keyboard_input_source())? };
        let ascii = unsafe {
            RetainedInputSource::from_copy(
                tis_copy_current_ascii_capable_keyboard_layout_input_source(),
            )?
        };
        if current.has_same_id(&ascii) {
            return None;
        }
        let status = ascii.select();
        if status != 0 {
            tracing::debug!(status, "failed to switch host input source for prefix mode");
            return None;
        }
        Some(InputSourceRestore { previous: current })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn noop_input_source_satisfies_trait() {
        let mut source: Box<dyn PrefixInputSource> = Box::new(NoopInputSource);
        source.switch_to_ascii();
        source.restore();
    }
}
