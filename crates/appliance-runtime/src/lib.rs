mod doctor;
mod sandbox;

pub use doctor::{
    DEFAULT_KVM_PATH, DoctorError, DoctorReport, HostPlatform, KvmInfo, check_kvm, run_doctor,
};
pub use sandbox::{
    EMBEDDED_RUNTIME_SHA256, EMBEDDED_RUNTIME_VERSION, ProvisionedRuntime, default_home,
    provision_embedded,
};

#[derive(Debug, Default)]
pub struct Runtime;

impl Runtime {
    pub fn new() -> Self {
        Self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn constructs_runtime() {
        let _runtime = Runtime::new();
    }
}
