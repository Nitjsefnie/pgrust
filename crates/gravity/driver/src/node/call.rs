//! A pipeline's call.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Call {
    pub out_cap: u32,
    pub resume: bool,
}

impl Call {
    pub const fn batch(out_cap: u32) -> Call {
        Call {
            out_cap,
            resume: false,
        }
    }

    pub const fn resume(out_cap: u32) -> Call {
        Call {
            out_cap,
            resume: true,
        }
    }
}
