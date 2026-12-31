//! The ICU calls initdb.c makes about a locale, from the library the server loads.

use std::ffi::{c_char, c_int, c_void, CStr, CString};

type ToLanguageTag = unsafe extern "C" fn(*const c_char, *mut c_char, i32, i8, *mut c_int) -> i32;
type GetLanguage = unsafe extern "C" fn(*const c_char, *mut c_char, i32, *mut c_int) -> i32;
type CountAvailable = unsafe extern "C" fn() -> i32;
type GetAvailable = unsafe extern "C" fn(i32) -> *const c_char;
type ErrorName = unsafe extern "C" fn(c_int) -> *const c_char;

struct Api {
    to_language_tag: ToLanguageTag,
    get_language: GetLanguage,
    count_available: CountAvailable,
    get_available: GetAvailable,
    error_name: ErrorName,
}

const NOT_TERMINATED: c_int = -124;
const BUFFER_OVERFLOW: c_int = 15;

impl Api {
    fn load() -> Option<Api> {
        (50..=90).rev().find_map(|major| {
            let name = CString::new(format!("libicuuc.so.{major}")).unwrap();
            // SAFETY: a NUL-terminated name; the library stays loaded.
            let lib = unsafe { libc::dlopen(name.as_ptr(), libc::RTLD_NOW) };
            let sym = |s: &str| -> Option<*mut c_void> {
                let s = CString::new(format!("{s}_{major}")).unwrap();
                // SAFETY: `lib` is a live handle (checked below), the name NUL-terminated.
                Some(unsafe { libc::dlsym(lib, s.as_ptr()) }).filter(|p| !p.is_null())
            };
            if lib.is_null() {
                return None;
            }
            // SAFETY: each address is that of the ICU function whose C signature the type states.
            unsafe {
                Some(Api {
                    to_language_tag: std::mem::transmute::<*mut c_void, ToLanguageTag>(sym(
                        "uloc_toLanguageTag",
                    )?),
                    get_language: std::mem::transmute::<*mut c_void, GetLanguage>(sym(
                        "uloc_getLanguage",
                    )?),
                    count_available: std::mem::transmute::<*mut c_void, CountAvailable>(sym(
                        "uloc_countAvailable",
                    )?),
                    get_available: std::mem::transmute::<*mut c_void, GetAvailable>(sym(
                        "uloc_getAvailable",
                    )?),
                    error_name: std::mem::transmute::<*mut c_void, ErrorName>(sym("u_errorName")?),
                })
            }
        })
    }

    /// A string ICU writes into a buffer that is doubled until it fits.
    fn string(&self, call: impl Fn(*mut c_char, i32, *mut c_int)) -> Result<String, String> {
        let mut buf = vec![0u8; 32];
        loop {
            let mut status = 0;
            call(buf.as_mut_ptr().cast(), buf.len() as i32, &mut status);
            if status == BUFFER_OVERFLOW || status == NOT_TERMINATED {
                buf = vec![0u8; buf.len() * 2];
            } else if status > 0 {
                // SAFETY: u_errorName returns a static string for every code.
                return Err(unsafe { CStr::from_ptr((self.error_name)(status)) }
                    .to_string_lossy()
                    .into_owned());
            } else {
                return Ok(CStr::from_bytes_until_nul(&buf)
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned());
            }
        }
    }

    fn language(&self, loc: &CStr) -> Result<String, String> {
        // SAFETY: ICU writes at most `n` bytes at `b`.
        self.string(|b, n, st| unsafe {
            (self.get_language)(loc.as_ptr(), b, n, st);
        })
    }
}

/// `icu_language_tag` and `icu_validate_locale`: the BCP47 language tag of `locale`, whose language ICU knows.
pub fn language_tag(locale: &str) -> Result<String, String> {
    let api = Api::load().ok_or("ICU is not supported in this build")?;
    let loc = CString::new(locale).map_err(|e| e.to_string())?;
    // SAFETY: ICU writes at most `n` bytes at `b`.
    let tag = api
        .string(|b, n, st| unsafe {
            (api.to_language_tag)(loc.as_ptr(), b, n, 1, st);
        })
        .map_err(|e| format!("could not convert locale name \"{locale}\" to language tag: {e}"))?;
    println!("Using language tag \"{tag}\" for ICU locale \"{locale}\".");
    let c_tag = CString::new(tag.as_str()).map_err(|e| e.to_string())?;
    let lang = api
        .language(&c_tag)
        .map_err(|e| format!("could not get language from locale \"{tag}\": {e}"))?;
    let known = ["", "root", "und"].contains(&lang.as_str())
        // SAFETY: an index below the count names a static string.
        || (0..unsafe { (api.count_available)() }).any(|i| api.language(unsafe { CStr::from_ptr((api.get_available)(i)) }).is_ok_and(|l| l == lang));
    if known {
        Ok(tag)
    } else {
        Err(format!("locale \"{tag}\" has unknown language \"{lang}\""))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_locale_becomes_its_language_tag() {
        if Api::load().is_none() {
            assert_eq!(
                language_tag("en-US").unwrap_err(),
                "ICU is not supported in this build"
            );
            return;
        }
        assert_eq!(language_tag("en_US").unwrap(), "en-US");
        assert_eq!(
            language_tag("und@colNumeric=yes;colStrength=secondary;colCaseLevel=yes").unwrap(),
            "und-u-kc-kn-ks-level2"
        );
        assert!(language_tag("xyzzy")
            .unwrap_err()
            .contains("has unknown language \"xyzzy\""));
        assert!(language_tag("not a locale!")
            .unwrap_err()
            .contains("to language tag: U_ILLEGAL_ARGUMENT_ERROR"));
    }
}
