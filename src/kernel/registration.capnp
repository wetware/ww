@0xc6dd37d0c5f26fe5;

using System = import "/system.capnp";

struct ExecutionCeiling @0xf44bb5a5e3c63521 {
  # Missing scopes deny the corresponding issuance route. Intersect each
  # with independent Host policy, acquisition grants and backend availability.
  # PID0 can request both container acquisition and one exact prepared
  # profile. Registration checks the profile pin independently of the
  # acquireContainers opt-in. The issuer advertises containers.any within
  # that private ceiling. A public containers.only scope cannot retain
  # unresolved source access. The direct route never grants container pull.
  runtime @0 :System.ExecutionScope;
  direct @1 :System.ExecutionScope;
  limits @2 :System.ResourceLimits;
}

# Private bootstrap contract. Only the trusted PID0 root graft carries this.
interface Registrar @0x835f193463e303bf {
  install @0 (policy :PolicyService, execution :ExecutionCeiling) -> ();
  # Omission disables execution issuance. Host restrictions still apply.
}

# The selected policy acknowledges initialization on the same capability
# that will answer Terminal's AuthPolicy calls. Never probe with a login key.
interface PolicyService @0xb069e9b37998e62d extends(System.AuthPolicy) {
  ready @0 () -> ();
}
