@0xc6dd37d0c5f26fe5;

using System = import "/system.capnp";

struct ExecutionCeiling {
  union {
    disabled @0 :Void;
    images @1 :List(Text);
    # Permit only Executors for these canonical bytecode CIDs.
    general @2 :Void;
    # Permit both Runtime and image-bound Executor grants.
  }
  lifetime @3 :System.FuelLimit;
  perEpoch @4 :System.FuelLimit;
}

# Private bootstrap contract. Only the trusted PID0 root graft carries this.
interface Registrar {
  install @0 (policy :PolicyService, execution :ExecutionCeiling) -> ();
  # Omission disables execution issuance. Host restrictions still apply.
}

# The selected policy acknowledges initialization on the same capability
# that will answer Terminal's AuthPolicy calls. Never probe with a login key.
interface PolicyService extends(System.AuthPolicy) {
  ready @0 () -> ();
}
