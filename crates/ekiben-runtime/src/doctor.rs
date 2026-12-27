use std::fmt;
use std::fs::{self, OpenOptions};
use std::io;
use std::os::fd::{FromRawFd, IntoRawFd};
use std::path::{Path, PathBuf};

use kvm_ioctls::Kvm;

pub const DEFAULT_KVM_PATH: &str = "/dev/kvm";
const SUPPORTED_KVM_API_VERSION: i32 = 12;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HostPlatform {
    pub os: &'static str,
    pub arch: &'static str,
}

impl HostPlatform {
    pub fn current() -> Self {
        Self {
            os: std::env::consts::OS,
            arch: std::env::consts::ARCH,
        }
    }

    pub fn is_supported(&self) -> bool {
        self.os == "linux" && self.arch == "x86_64"
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KvmInfo {
    pub device: PathBuf,
    pub api_version: i32,
}

#[derive(Debug)]
pub struct DoctorReport {
    pub platform: HostPlatform,
    pub kvm: Result<KvmInfo, DoctorError>,
}

#[derive(Debug)]
pub enum DoctorError {
    UnsupportedPlatform {
        os: &'static str,
        arch: &'static str,
    },
    MissingKvmDevice {
        path: PathBuf,
    },
    InsufficientPermissions {
        path: PathBuf,
        source: io::Error,
    },
    KvmDeviceError {
        path: PathBuf,
        source: io::Error,
    },
    IncompatibleKvmApi {
        path: PathBuf,
        expected: i32,
        found: i32,
    },
    VirtualizationUnavailable {
        path: PathBuf,
        source: io::Error,
    },
}

impl fmt::Display for DoctorError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedPlatform { os, arch } => {
                write!(
                    f,
                    "unsupported platform {os}/{arch}; appliance requires linux/x86_64"
                )
            }
            Self::MissingKvmDevice { path } => write!(
                f,
                "{} does not exist; ensure the KVM kernel module is loaded and the device node is available",
                path.display()
            ),
            Self::InsufficientPermissions { path, source } => write!(
                f,
                "cannot open {} read-write: {source}; grant the current user read-write access to the device, for example by adding the user to the kvm group",
                path.display()
            ),
            Self::KvmDeviceError { path, source } => write!(
                f,
                "cannot access {}: {source}; check the device node and its permissions",
                path.display()
            ),
            Self::IncompatibleKvmApi { path, found, .. } if *found < 0 => write!(
                f,
                "{} did not respond to KVM_GET_API_VERSION; ensure it is a KVM device node backed by a compatible kernel module",
                path.display()
            ),
            Self::IncompatibleKvmApi {
                path,
                expected,
                found,
            } => write!(
                f,
                "{} exposes KVM API version {found}, but version {expected} is required; ensure the KVM kernel module matches the running kernel",
                path.display()
            ),
            Self::VirtualizationUnavailable { path, source } => write!(
                f,
                "KVM is accessible at {}, but creating an empty VM failed: {source}; verify that hardware virtualization is enabled in firmware and supported by the CPU",
                path.display()
            ),
        }
    }
}

impl std::error::Error for DoctorError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::InsufficientPermissions { source, .. }
            | Self::KvmDeviceError { source, .. }
            | Self::VirtualizationUnavailable { source, .. } => Some(source),
            _ => None,
        }
    }
}

pub fn run_doctor() -> DoctorReport {
    let platform = HostPlatform::current();
    let kvm = if platform.is_supported() {
        check_kvm(Path::new(DEFAULT_KVM_PATH))
    } else {
        Err(DoctorError::UnsupportedPlatform {
            os: platform.os,
            arch: platform.arch,
        })
    };

    DoctorReport { platform, kvm }
}

pub fn check_kvm(path: &Path) -> Result<KvmInfo, DoctorError> {
    fs::metadata(path).map_err(|error| classify_io_error(path, error))?;

    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .map_err(|error| classify_io_error(path, error))?;

    let raw_fd = file.into_raw_fd();
    // SAFETY: `raw_fd` is an exclusively owned open file descriptor transferred from `file`.
    let kvm = unsafe { Kvm::from_raw_fd(raw_fd) };

    let api_version = kvm.get_api_version();
    if api_version != SUPPORTED_KVM_API_VERSION {
        return Err(DoctorError::IncompatibleKvmApi {
            path: path.to_path_buf(),
            expected: SUPPORTED_KVM_API_VERSION,
            found: api_version,
        });
    }

    let vm = kvm
        .create_vm()
        .map_err(|error| DoctorError::VirtualizationUnavailable {
            path: path.to_path_buf(),
            source: io::Error::from_raw_os_error(error.errno()),
        })?;
    drop(vm);

    Ok(KvmInfo {
        device: path.to_path_buf(),
        api_version,
    })
}

fn classify_io_error(path: &Path, error: io::Error) -> DoctorError {
    match error.kind() {
        io::ErrorKind::NotFound => DoctorError::MissingKvmDevice {
            path: path.to_path_buf(),
        },
        io::ErrorKind::PermissionDenied => DoctorError::InsufficientPermissions {
            path: path.to_path_buf(),
            source: error,
        },
        _ => DoctorError::KvmDeviceError {
            path: path.to_path_buf(),
            source: error,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn unused_path(name: &str) -> PathBuf {
        let mut path = std::env::temp_dir();
        path.push(format!(
            "appliance-doctor-test-{}-{name}",
            std::process::id()
        ));
        let _ = fs::remove_file(&path);
        path
    }

    #[test]
    fn detects_current_platform() {
        let platform = HostPlatform::current();
        assert_eq!(platform.os, std::env::consts::OS);
        assert_eq!(platform.arch, std::env::consts::ARCH);
    }

    #[test]
    fn supports_linux_x86_64() {
        let platform = HostPlatform {
            os: "linux",
            arch: "x86_64",
        };
        assert!(platform.is_supported());
    }

    #[test]
    fn rejects_unsupported_platforms() {
        let platforms = [
            HostPlatform {
                os: "macos",
                arch: "aarch64",
            },
            HostPlatform {
                os: "linux",
                arch: "aarch64",
            },
            HostPlatform {
                os: "windows",
                arch: "x86_64",
            },
        ];

        for platform in platforms {
            assert!(!platform.is_supported());
        }
    }

    #[test]
    fn reports_missing_device() {
        let path = unused_path("missing");
        let error = check_kvm(&path).unwrap_err();
        assert!(matches!(
            error,
            DoctorError::MissingKvmDevice { path: ref missing } if missing == &path
        ));
    }

    #[test]
    fn reports_incompatible_api_for_non_kvm_file() {
        let path = unused_path("not-kvm");
        let mut file = fs::File::create(&path).unwrap();
        file.write_all(b"not a kvm device").unwrap();
        drop(file);

        let result = check_kvm(&path);
        let _ = fs::remove_file(&path);

        assert!(matches!(
            result,
            Err(DoctorError::IncompatibleKvmApi {
                expected: SUPPORTED_KVM_API_VERSION,
                found: -1,
                ..
            })
        ));
    }

    #[test]
    fn classifies_permission_denied() {
        let path = Path::new("/dev/kvm");
        let error = io::Error::new(io::ErrorKind::PermissionDenied, "denied");
        assert!(matches!(
            classify_io_error(path, error),
            DoctorError::InsufficientPermissions { .. }
        ));
    }

    #[test]
    fn classifies_missing_device() {
        let path = Path::new("/dev/kvm");
        let error = io::Error::new(io::ErrorKind::NotFound, "missing");
        assert!(matches!(
            classify_io_error(path, error),
            DoctorError::MissingKvmDevice { .. }
        ));
    }

    #[test]
    fn classifies_other_device_errors() {
        let path = Path::new("/dev/kvm");
        let error = io::Error::new(io::ErrorKind::InvalidInput, "invalid");
        assert!(matches!(
            classify_io_error(path, error),
            DoctorError::KvmDeviceError { .. }
        ));
    }
}
