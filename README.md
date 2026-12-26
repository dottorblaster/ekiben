# appliance

`appliance` compiles an arbitrary Linux OCI image and an executable workload into a single native executable. The resulting appliance runs rootless, provisions offline, and uses hardware-backed isolation.

## Current status

Initial support targets Linux x86_64 with KVM. MicroVM lifecycle management is provided by the `appliance-runtime` library; the `appliance-cli` crate builds the `appliance` binary.

Microsandbox integration has not been started. `appliance doctor` checks the host platform and verifies that `/dev/kvm` can be opened and used to create an empty VM.
