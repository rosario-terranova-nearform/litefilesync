use std::path::Path;

use crate::RelativePath;

/// The requested path case-matching policy.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub enum CaseSensitivity {
    /// Use read-only filesystem detection, failing safe when it is unavailable.
    #[default]
    Auto,
    /// Treat case-distinct paths as different entries.
    Sensitive,
    /// Associate paths whose components differ only by case.
    Insensitive,
}

/// Case-matching information reported by a filesystem.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum CaseSensitivityCapability {
    Sensitive,
    Insensitive,
    /// The platform cannot reliably report the behavior for this root.
    Unknown,
}

/// Detects path case sensitivity without creating, modifying or deleting files.
///
/// macOS provides a volume query and Windows provides a per-directory query.
/// Other platforms currently return [`CaseSensitivityCapability::Unknown`],
/// which makes automatic comparison reject ambiguous case-only associations.
pub fn detect_case_sensitivity(root: impl AsRef<Path>) -> CaseSensitivityCapability {
    platform::detect(root.as_ref())
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum CaseMatching {
    Sensitive,
    Insensitive,
    Unknown,
}

pub(crate) fn resolve_case_matching(
    requested: CaseSensitivity,
    left_root: &Path,
    right_root: &Path,
) -> CaseMatching {
    match requested {
        CaseSensitivity::Sensitive => CaseMatching::Sensitive,
        CaseSensitivity::Insensitive => CaseMatching::Insensitive,
        CaseSensitivity::Auto => resolve_detected(
            detect_case_sensitivity(left_root),
            detect_case_sensitivity(right_root),
        ),
    }
}

fn resolve_detected(
    left: CaseSensitivityCapability,
    right: CaseSensitivityCapability,
) -> CaseMatching {
    if left == CaseSensitivityCapability::Insensitive
        || right == CaseSensitivityCapability::Insensitive
    {
        CaseMatching::Insensitive
    } else if left == CaseSensitivityCapability::Sensitive
        && right == CaseSensitivityCapability::Sensitive
    {
        CaseMatching::Sensitive
    } else {
        CaseMatching::Unknown
    }
}

/// A path key that folds valid Unicode without applying normalization and
/// preserves non-Unicode components as distinct native values.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) struct CaseKey(Vec<CaseKeyComponent>);

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
enum CaseKeyComponent {
    Unicode(String),
    #[cfg(unix)]
    Bytes(Vec<u8>),
    #[cfg(windows)]
    Wide(Vec<u16>),
    #[cfg(not(any(unix, windows)))]
    Opaque(std::ffi::OsString),
}

impl CaseKey {
    pub(crate) fn new(path: &RelativePath) -> Self {
        let components = path
            .as_path()
            .components()
            .map(|component| {
                let std::path::Component::Normal(part) = component else {
                    unreachable!("RelativePath contains only normal components")
                };
                CaseKeyComponent::new(part)
            })
            .collect();
        Self(components)
    }
}

impl CaseKeyComponent {
    fn new(part: &std::ffi::OsStr) -> Self {
        if let Some(text) = part.to_str() {
            return Self::Unicode(text.chars().flat_map(char::to_lowercase).collect());
        }

        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            Self::Bytes(part.as_bytes().iter().map(u8::to_ascii_lowercase).collect())
        }

        #[cfg(windows)]
        {
            use std::os::windows::ffi::OsStrExt;
            Self::Wide(
                part.encode_wide()
                    .map(|unit| {
                        if (u16::from(b'A')..=u16::from(b'Z')).contains(&unit) {
                            unit + u16::from(b'a' - b'A')
                        } else {
                            unit
                        }
                    })
                    .collect(),
            )
        }

        #[cfg(not(any(unix, windows)))]
        {
            Self::Opaque(part.to_os_string())
        }
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    use std::path::Path;

    use super::CaseSensitivityCapability;

    pub(super) fn detect(root: &Path) -> CaseSensitivityCapability {
        let Ok(root) = CString::new(root.as_os_str().as_bytes()) else {
            return CaseSensitivityCapability::Unknown;
        };

        // SAFETY: `root` is NUL-terminated and remains alive for the call.
        // `_PC_CASE_SENSITIVE` is a read-only query and returns zero or one
        // when supported by the volume containing the path.
        match unsafe { libc::pathconf(root.as_ptr(), libc::_PC_CASE_SENSITIVE) } {
            0 => CaseSensitivityCapability::Insensitive,
            1 => CaseSensitivityCapability::Sensitive,
            _ => CaseSensitivityCapability::Unknown,
        }
    }
}

#[cfg(windows)]
mod platform {
    use std::fs::OpenOptions;
    use std::mem::size_of;
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use std::path::Path;
    use std::ptr;

    use windows_sys::Win32::Storage::FileSystem::{
        FileCaseSensitiveInfo, GetFileInformationByHandleEx, FILE_FLAG_BACKUP_SEMANTICS,
    };

    use super::CaseSensitivityCapability;

    const FILE_CS_FLAG_CASE_SENSITIVE_DIR: u32 = 1;

    /// Layout of FILE_CASE_SENSITIVE_INFORMATION, which windows-sys 0.59
    /// does not export even though it exports FileCaseSensitiveInfo.
    #[repr(C)]
    #[derive(Default)]
    struct CaseSensitiveInfo {
        flags: u32,
    }

    pub(super) fn detect(root: &Path) -> CaseSensitivityCapability {
        let Ok(directory) = OpenOptions::new()
            .read(true)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(root)
        else {
            return CaseSensitivityCapability::Unknown;
        };
        let mut information = CaseSensitiveInfo::default();

        // SAFETY: the directory handle remains open, and `information` is a
        // writable value of the exact size required by FileCaseSensitiveInfo.
        let succeeded = unsafe {
            GetFileInformationByHandleEx(
                directory.as_raw_handle().cast(),
                FileCaseSensitiveInfo,
                ptr::from_mut(&mut information).cast(),
                size_of::<CaseSensitiveInfo>() as u32,
            )
        };

        if succeeded == 0 {
            CaseSensitivityCapability::Unknown
        } else if information.flags & FILE_CS_FLAG_CASE_SENSITIVE_DIR == 0 {
            CaseSensitivityCapability::Insensitive
        } else {
            CaseSensitivityCapability::Sensitive
        }
    }
}

#[cfg(not(any(target_os = "macos", windows)))]
mod platform {
    use std::path::Path;

    use super::CaseSensitivityCapability;

    pub(super) fn detect(_root: &Path) -> CaseSensitivityCapability {
        CaseSensitivityCapability::Unknown
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_uses_insensitive_matching_when_either_side_is_insensitive() {
        let combinations = [
            (
                CaseSensitivityCapability::Insensitive,
                CaseSensitivityCapability::Sensitive,
            ),
            (
                CaseSensitivityCapability::Sensitive,
                CaseSensitivityCapability::Insensitive,
            ),
            (
                CaseSensitivityCapability::Insensitive,
                CaseSensitivityCapability::Unknown,
            ),
            (
                CaseSensitivityCapability::Unknown,
                CaseSensitivityCapability::Insensitive,
            ),
        ];

        for (left, right) in combinations {
            assert_eq!(resolve_detected(left, right), CaseMatching::Insensitive);
        }
    }

    #[test]
    fn unicode_case_folding_does_not_normalize_or_lossy_convert() {
        let upper = CaseKey::new(&RelativePath::new("Ä/FILE").unwrap());
        let lower = CaseKey::new(&RelativePath::new("ä/file").unwrap());
        let composed = CaseKey::new(&RelativePath::new("é").unwrap());
        let decomposed = CaseKey::new(&RelativePath::new("e\u{301}").unwrap());

        assert_eq!(upper, lower);
        assert_ne!(composed, decomposed);
    }

    #[cfg(unix)]
    #[test]
    fn non_utf8_components_remain_distinct_and_fold_ascii_safely() {
        use std::ffi::OsString;
        use std::os::unix::ffi::OsStringExt;
        use std::path::PathBuf;

        let upper =
            RelativePath::new(PathBuf::from(OsString::from_vec(b"A\xff".to_vec()))).unwrap();
        let lower =
            RelativePath::new(PathBuf::from(OsString::from_vec(b"a\xff".to_vec()))).unwrap();
        let different =
            RelativePath::new(PathBuf::from(OsString::from_vec(b"a\xfe".to_vec()))).unwrap();

        assert_eq!(CaseKey::new(&upper), CaseKey::new(&lower));
        assert_ne!(CaseKey::new(&lower), CaseKey::new(&different));
    }

    #[test]
    fn auto_requires_both_sides_to_be_known_sensitive() {
        assert_eq!(
            resolve_detected(
                CaseSensitivityCapability::Sensitive,
                CaseSensitivityCapability::Sensitive
            ),
            CaseMatching::Sensitive
        );

        for unknown in [
            (
                CaseSensitivityCapability::Unknown,
                CaseSensitivityCapability::Sensitive,
            ),
            (
                CaseSensitivityCapability::Sensitive,
                CaseSensitivityCapability::Unknown,
            ),
            (
                CaseSensitivityCapability::Unknown,
                CaseSensitivityCapability::Unknown,
            ),
        ] {
            assert_eq!(
                resolve_detected(unknown.0, unknown.1),
                CaseMatching::Unknown
            );
        }
    }
}
