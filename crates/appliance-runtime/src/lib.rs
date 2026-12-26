mod doctor;

pub use doctor::{
    DEFAULT_KVM_PATH, DoctorError, DoctorReport, HostPlatform, KvmInfo, check_kvm, run_doctor,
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
