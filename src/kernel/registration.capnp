@0xc6dd37d0c5f26fe5;

using System = import "/system.capnp";

# Private bootstrap contract. Only the trusted PID0 root graft carries this.
interface Registrar {
  install @0 (policy :PolicyService) -> ();
}

# The selected policy acknowledges initialization on the same capability
# that will answer Terminal's AuthPolicy calls. Never probe with a login key.
interface PolicyService extends(System.AuthPolicy) {
  ready @0 () -> ();
}
