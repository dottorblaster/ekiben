use std::path::Path;

use appliance_runtime::{DEFAULT_KVM_PATH, check_kvm};

#[test]
#[ignore = "requires /dev/kvm and hardware virtualization"]
fn creates_and_drops_empty_vm_on_host() {
    let info = check_kvm(Path::new(DEFAULT_KVM_PATH)).expect("host KVM check failed");
    assert_eq!(info.api_version, 12);
}
