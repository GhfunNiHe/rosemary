//! The `<fenv.h>` calls whose argument is a whole `fenv_t`.
//!
//! Darwin's `fenv_t` is sixteen bytes on both x86-64 (x87 control/status words
//! and `MXCSR`) and aarch64 (`__fpsr` and `__fpcr` as `u64`); glibc's differs
//! in layout and size on both architectures. A host `fegetenv` either overruns
//! the caller's buffer (x86-64) or writes fields in the wrong order and width
//! (aarch64). The calls taking only exception bits or a rounding mode agree in
//! constants and pass through.

use core::arch::asm;
use core::ffi::c_int;

#[cfg(target_arch = "x86_64")]
mod arch {
    use super::*;

    /// Darwin's `FE_ALL_EXCEPT`, which unlike glibc's includes `FE_DENORMALOPERAND`.
    pub const FE_ALL_EXCEPT: u16 = 0x3f;
    /// The `MXCSR` exception masks sit this far above the matching status flags.
    const MXCSR_MASK_SHIFT: u32 = 7;
    /// `MXCSR`'s flush-to-zero and denormals-are-zero bits.
    const MXCSR_FTZ_DAZ: u32 = 0x8040;
    const X87_CONTROL_DEFAULT: u16 = 0x037f;
    const MXCSR_DEFAULT: u32 = 0x1f80;

    /// Darwin's x86-64 `fenv_t`.
    #[repr(C)]
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct Fenv {
        pub(super) control: u16,
        pub(super) status: u16,
        pub(super) mxcsr: u32,
        reserved: [u8; 8],
    }

    /// What `fnstenv` stores in 64-bit mode.
    #[repr(C)]
    #[derive(Default)]
    pub(super) struct X87Env {
        pub(super) control: u16,
        _reserved1: u16,
        pub(super) status: u16,
        _reserved2: u16,
        _rest: [u32; 5],
    }

    /// `FE_DFL_ENV` and its sibling are addresses of libSystem data, not sentinels.
    pub static FE_DFL_ENV: Fenv = Fenv {
        control: X87_CONTROL_DEFAULT,
        status: 0,
        mxcsr: MXCSR_DEFAULT,
        reserved: [0; 8],
    };

    pub static FE_DFL_DISABLE_SSE_DENORMS_ENV: Fenv = Fenv {
        mxcsr: MXCSR_DEFAULT | MXCSR_FTZ_DAZ,
        ..FE_DFL_ENV
    };

    fn store_x87() -> X87Env {
        let mut env = X87Env::default();
        // SAFETY: `fnstenv` writes exactly the 28 bytes of an `X87Env`. It also masks
        // every x87 exception, which is why each caller loads an environment back.
        unsafe { asm!("fnstenv [{}]", in(reg) &raw mut env, options(nostack)) };
        env
    }

    fn load_x87(env: &X87Env) {
        // SAFETY: an environment `fnstenv` produced, possibly with its control and
        // status words replaced.
        unsafe { asm!("fldenv [{}]", in(reg) env, options(nostack, readonly)) };
    }

    fn mxcsr() -> u32 {
        let mut value = 0u32;
        // SAFETY: stores four bytes into `value`.
        unsafe { asm!("stmxcsr [{}]", in(reg) &raw mut value, options(nostack)) };
        value
    }

    fn set_mxcsr(value: u32) {
        // SAFETY: loads four bytes from `value`. Reserved bits set would fault, and
        // only a guest's own corrupted environment can carry them.
        unsafe { asm!("ldmxcsr [{}]", in(reg) &value, options(nostack, readonly)) };
    }

    pub fn current() -> Fenv {
        let x87 = store_x87();
        load_x87(&x87);
        Fenv {
            control: x87.control,
            status: x87.status,
            mxcsr: mxcsr(),
            reserved: [0; 8],
        }
    }

    pub fn install(env: &Fenv) {
        let mut x87 = store_x87();
        x87.control = env.control;
        x87.status = env.status;
        load_x87(&x87);
        set_mxcsr(env.mxcsr);
    }

    pub fn hold_except() -> Fenv {
        let saved = current();
        install(&Fenv {
            control: saved.control | FE_ALL_EXCEPT,
            status: saved.status & !FE_ALL_EXCEPT,
            mxcsr: (saved.mxcsr | (u32::from(FE_ALL_EXCEPT) << MXCSR_MASK_SHIFT))
                & !u32::from(FE_ALL_EXCEPT),
            reserved: [0; 8],
        });
        saved
    }

    pub fn update_env(env: &Fenv) {
        let now = current();
        let raised = (now.status | now.mxcsr as u16) & FE_ALL_EXCEPT;
        install(env);
        let mut x87 = store_x87();
        x87.status |= raised;
        load_x87(&x87);
        // Delivers the trap for any flag the restored environment leaves unmasked.
        // SAFETY: `fwait` has no operands.
        unsafe { asm!("fwait", options(nostack, nomem)) };
    }
}

#[cfg(target_arch = "aarch64")]
mod arch {
    use super::*;

    /// Darwin's arm64 `FE_ALL_EXCEPT` (IO, DZ, OF, UF, IX, IDC).
    pub const FE_ALL_EXCEPT: u64 = 0x9f;
    /// Exception trap enable bits in `FPCR` sit eight bits above `FPSR` flags.
    const FPCR_TRAP_ENABLE_MASK: u64 = FE_ALL_EXCEPT << 8;
    /// `FPCR.FZ` (bit 24): flush denormalized results to zero.
    const FPCR_FZ: u64 = 1 << 24;

    /// Darwin's arm64 `fenv_t`.
    #[repr(C)]
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct Fenv {
        pub(super) fpsr: u64,
        pub(super) fpcr: u64,
    }

    /// `FE_DFL_ENV` and its sibling are addresses of libSystem data, not sentinels.
    pub static FE_DFL_ENV: Fenv = Fenv { fpsr: 0, fpcr: 0 };

    pub static FE_DFL_DISABLE_DENORMS_ENV: Fenv = Fenv {
        fpsr: 0,
        fpcr: FPCR_FZ,
    };

    fn read_fpsr() -> u64 {
        let value: u64;
        // SAFETY: reading `fpsr` has no side effects.
        unsafe { asm!("mrs {}, fpsr", out(reg) value, options(nostack, nomem)) };
        value
    }

    fn write_fpsr(value: u64) {
        // SAFETY: writing `fpsr` updates only this thread's FP status flags.
        unsafe { asm!("msr fpsr, {}", in(reg) value, options(nostack, nomem)) };
    }

    fn read_fpcr() -> u64 {
        let value: u64;
        // SAFETY: reading `fpcr` has no side effects.
        unsafe { asm!("mrs {}, fpcr", out(reg) value, options(nostack, nomem)) };
        value
    }

    fn write_fpcr(value: u64) {
        // SAFETY: writing `fpcr` updates only this thread's FP control register.
        unsafe { asm!("msr fpcr, {}", in(reg) value, options(nostack, nomem)) };
    }

    pub fn current() -> Fenv {
        Fenv {
            fpsr: read_fpsr(),
            fpcr: read_fpcr(),
        }
    }

    pub fn install(env: &Fenv) {
        write_fpsr(env.fpsr);
        write_fpcr(env.fpcr);
    }

    pub fn hold_except() -> Fenv {
        let saved = current();
        write_fpsr(saved.fpsr & !FE_ALL_EXCEPT);
        write_fpcr(saved.fpcr & !FPCR_TRAP_ENABLE_MASK);
        saved
    }

    pub fn update_env(env: &Fenv) {
        let raised = read_fpsr() & FE_ALL_EXCEPT;
        install(env);
        if raised != 0 {
            // FIXME (ACCURACY): FPSR restores flags but does not deliver enabled traps.
            write_fpsr(read_fpsr() | raised);
        }
    }
}

pub use arch::Fenv;

/// `int fegetenv(fenv_t *envp)`.
pub unsafe extern "C" fn fegetenv(envp: *mut Fenv) -> c_int {
    // SAFETY: the caller passes a writable `fenv_t`.
    unsafe { envp.write(arch::current()) };
    0
}

/// `int fesetenv(const fenv_t *envp)`.
pub unsafe extern "C" fn fesetenv(envp: *const Fenv) -> c_int {
    // SAFETY: the caller passes a readable `fenv_t`, `FE_DFL_ENV` included.
    arch::install(unsafe { &*envp });
    0
}

/// `int feholdexcept(fenv_t *envp)`: save, then clear every flag and mask every
/// exception.
pub unsafe extern "C" fn feholdexcept(envp: *mut Fenv) -> c_int {
    let saved = arch::hold_except();
    // SAFETY: as `fegetenv`.
    unsafe { envp.write(saved) };
    0
}

/// `int feupdateenv(const fenv_t *envp)`: install `envp`, then raise what was
/// raised before it.
pub unsafe extern "C" fn feupdateenv(envp: *const Fenv) -> c_int {
    // SAFETY: as `fesetenv`.
    arch::update_env(unsafe { &*envp });
    0
}

#[cfg(target_arch = "x86_64")]
exports::exports! {
    functions in crate::library::SYSTEM_M {
        "fegetenv" => fegetenv,
        "fesetenv" => fesetenv,
        "feholdexcept" => feholdexcept,
        "feupdateenv" => feupdateenv,
    }
    data {
        // C identifiers begin with `_`, in addition to Mach-O's leading one.
        "__FE_DFL_ENV" => &raw const arch::FE_DFL_ENV as usize as u64,
        "__FE_DFL_DISABLE_SSE_DENORMS_ENV" => &raw const arch::FE_DFL_DISABLE_SSE_DENORMS_ENV as usize as u64,
    }
}

#[cfg(target_arch = "aarch64")]
exports::exports! {
    functions in crate::library::SYSTEM_M {
        "fegetenv" => fegetenv,
        "fesetenv" => fesetenv,
        "feholdexcept" => feholdexcept,
        "feupdateenv" => feupdateenv,
    }
    data {
        // C identifiers begin with `_`, in addition to Mach-O's leading one.
        "__FE_DFL_ENV" => &raw const arch::FE_DFL_ENV as usize as u64,
        "__FE_DFL_DISABLE_DENORMS_ENV" => &raw const arch::FE_DFL_DISABLE_DENORMS_ENV as usize as u64,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_environment_is_sixteen_bytes() {
        assert_eq!(size_of::<Fenv>(), 16);
        #[cfg(target_arch = "x86_64")]
        assert_eq!(size_of::<arch::X87Env>(), 28);
    }

    /// The overrun that smashed the JVM's stack canary.
    #[test]
    fn fegetenv_stays_inside_the_callers_environment() {
        #[repr(C)]
        struct Guarded {
            env: std::mem::MaybeUninit<Fenv>,
            sentinel: [u8; 16],
        }
        let mut buffer = Guarded {
            env: std::mem::MaybeUninit::uninit(),
            sentinel: [0xa5; 16],
        };
        // SAFETY: MaybeUninit provides Fenv's size and alignment.
        unsafe { fegetenv(buffer.env.as_mut_ptr()) };
        assert_eq!(buffer.sentinel, [0xa5; 16]);
    }

    #[cfg(target_arch = "x86_64")]
    #[test]
    fn a_saved_rounding_mode_comes_back() {
        const ROUND_UP_X87: u16 = 0x0800;
        const ROUND_UP_SSE: u32 = 0x4000;
        let mut saved = arch::FE_DFL_ENV;
        // SAFETY: valid environments on both sides.
        unsafe {
            fegetenv(&mut saved);
            fesetenv(&Fenv {
                control: saved.control | ROUND_UP_X87,
                mxcsr: saved.mxcsr | ROUND_UP_SSE,
                ..saved
            });
            assert_eq!(arch::current().mxcsr & ROUND_UP_SSE, ROUND_UP_SSE);
            fesetenv(&saved);
        }
        assert_eq!(arch::current(), saved);
    }

    #[cfg(target_arch = "aarch64")]
    #[test]
    fn a_saved_rounding_mode_comes_back() {
        // `FPCR.RMode` bits [23:22]: 0b01 = round toward +Inf.
        const ROUND_UP_FPCR: u64 = 1 << 22;
        let mut saved = arch::FE_DFL_ENV;
        // SAFETY: valid environments on both sides.
        unsafe {
            fegetenv(&mut saved);
            fesetenv(&Fenv {
                fpcr: (saved.fpcr & !(3 << 22)) | ROUND_UP_FPCR,
                ..saved
            });
            assert_eq!(arch::current().fpcr & (3 << 22), ROUND_UP_FPCR);
            fesetenv(&saved);
        }
        assert_eq!(arch::current(), saved);
    }

    #[test]
    fn holding_masks_and_clears_and_updating_restores() {
        let mut saved = arch::FE_DFL_ENV;
        // SAFETY: valid environments on both sides.
        unsafe {
            feholdexcept(&mut saved);
            let held = arch::current();
            #[cfg(target_arch = "x86_64")]
            {
                assert_eq!(held.control & arch::FE_ALL_EXCEPT, arch::FE_ALL_EXCEPT);
                assert_eq!(held.mxcsr & u32::from(arch::FE_ALL_EXCEPT), 0);
            }
            #[cfg(target_arch = "aarch64")]
            {
                assert_eq!(held.fpsr & arch::FE_ALL_EXCEPT, 0);
                assert_eq!(held.fpcr & (arch::FE_ALL_EXCEPT << 8), 0);
            }
            feupdateenv(&saved);
        }
        #[cfg(target_arch = "x86_64")]
        assert_eq!(arch::current().control, saved.control);
        #[cfg(target_arch = "aarch64")]
        assert_eq!(arch::current().fpcr, saved.fpcr);
    }
}
