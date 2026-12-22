# Concurrent reauthentication after policy replacement

Build the [policy Cell probes](README.md#reproduce). The
[recovery test](../../policy_cell/recovery.rs) uses one development Host
in the test process. It starts two consecutive `kernel::Generation` instances
with the same Host swarm, admission budget, readiness gate and epoch channel.
Each client owns an independent libp2p memory swarm. Recovery opens fresh
Terminal streams over existing Noise/Yamux connections. The fixture uses
disposable FHS images, test PID0 and a policy Cell. It requires no installed
identity, stock owner activation, Kubo daemon or live Stem.

## Run

Start with three clients. The default control opens streams serially and
submits all signed logins together. Run the native commit race separately
to exercise a late policy reply after replacement.

```sh
cargo test --locked -p ww --test policy_cell -- concurrent_reauthentication --ignored --nocapture
cargo test --locked -p wetware-authority --lib -- losing_attempts_cannot_activate_after_policy_returns
```

For resource measurements, run the debug test executable printed by Cargo
directly. The following macOS example extracts its path and runs one process
per schedule. Linux users can substitute GNU time with `-v`. Increase
`WW_TEST_CLIENTS` only after checking the previous results. Reserve one
connection for the pending login.

```sh
test_bin=$(cargo test --locked -p ww --test policy_cell --no-run --message-format=json |
  python3 -c 'import json,sys
for line in sys.stdin:
    item = json.loads(line)
    if item.get("executable") and item["target"]["name"] == "policy_cell":
        print(item["executable"])')
for mode in staged sync demand bounded jitter; do
  WW_TEST_CLIENTS=3 WW_TEST_RECOVERY="$mode" RUST_LOG=libp2p_stream::shared=debug \
    /usr/bin/time -l "$test_bin" concurrent_reauthentication --ignored --nocapture || break
done
```

## Workload and checks

The baseline serially authenticates one client with fixture key 3 and
alternates keys 5 and 6 for the remaining clients. Each checks its session,
Stat presence, direct Leaf and a delegated Leaf across a separate two-party
RPC connection. Writers change and restore a value. Readers must receive
`PermissionDenied` on write.

Key 4 starts an additional login. The old policy writes a marker and holds
the authorization open. The harness advances the epoch and changes the
effective root on observing the marker. It checks readiness immediately.
Before stopping PID0 it requires every old graft and both Leaf reads to fail
and the pending login to return no session within two seconds. It checks old
references again after recovery. The native race test separately resumes a
paused authorization and checks that old execution grants cannot activate.

The replacement removes key 3, narrows key 5 to read-only and gives key 6
Stat and write access. Independent serial probes require two explicit denials
for key 3 around successful logins for keys 5, 6 and 4. All grant checks use
new test operations. No failed application operation is replayed.

| Schedule | Action after replacement readiness |
| --- | --- |
| `staged` | Open streams serially, then log in concurrently. Require a decision for every client. |
| `sync` | Start all stream opens and logins together. |
| `demand` | Model one new request every 100 ms. Authenticate at first demand. |
| `bounded` | Allow two concurrent opens through login completion across the cohort. |
| `jitter` | Apply full jitter of 0–1500 ms. After a disconnect or `Overloaded`, allow one fresh login after 0–3000 ms. Use seeds 1113 and 2226. |

## Interpret results

`baseline_ms` includes connections and grant checks. `retired_us` measures
completion of the immediate rejection checks. `ready_ms` covers the interval
from epoch advance through those checks, PID0 replacement and observed
readiness (5 ms polling). The test records each attempt relative to readiness.
Start includes opening a stream except in the staged control. Peak counts
use rolling half-open windows of one second and 100 ms. Latency uses
nearest-rank percentiles of successful login completion times since readiness,
including scheduled delays. Add `ready_ms` for time since invalidation.
Read latency alongside the number of grants. Disconnected clients have no
successful latency. CPU and maximum RSS cover the entire process, including
both boots, all clients and verification.

A passing test checks authority and requires at least one successful
recovery. Outside the staged control, inspect the counts for incomplete
recovery. `Denied` is a policy decision. `Overloaded` indicates proof
capacity exhaustion. Timeouts combine Terminal and client deadlines.
Disconnects have no typed decision. Compare them with the full-channel
debug event in [libp2p-stream](../../../vendor/libp2p-stream/src/shared.rs)
and Host admission events before attributing a cause.

The [listener](../../../crates/rpc/src/user_terminal.rs) shares a default
limit of 64 live VAT connections and uses a 10 s login deadline. The
[Terminal](../../../crates/authority/src/terminal.rs) limits concurrent
proofs to two per Terminal and 64 per process. Proof and policy each have
a 5 s timeout. The harness prints the configured connection limit and login
deadline. The client deadline adds one second to the login deadline.

The harness supplies the readiness signal and coordinates the bounded
schedule. Independent clients may lack both facilities. Hosts following
the same Stem can retire sessions together. Fixed retry intervals or
identical jitter seeds across clients can synchronize subsequent bursts.
The fixed seeds here reproduce the workload. These tests do not establish
a production retry policy or a capacity limit for other transports.
