# Authenticated native replacement and recovery

`ww upgrade` delegates native replacement to `UpgradeCoordinator`, the single
installation mutation owner. The local administrator and operating-system
service manager are trusted. The updater checks untrusted release artifacts,
configuration mistakes, cooperating-operation races, failed restarts, and
interrupted writes. It makes no protection claim against a malicious local
administrator.

The transaction follows this order:

```text
authenticate → stage → stop and confirm quiescence → replace
             → restart → check /readyz → commit or recover
```

Native replacement changes the Host executable and its authenticated provenance.
It preserves the FHS, identity, namespaces, service definition, enablement, and
publication authority. Managed replacement supports GNU ARM64 Linux/systemd and
ARM64 macOS LaunchAgents. Unsupported platforms and unmanaged replacement refuse.
Current native qualification results are recorded separately; enabling this
adapter in source does not authorize production activation or publication.

## Ordinary startup and FHS capture

`ww boot` requires no transaction-bound admission, launch permit, or instance
lease. Native-upgrade metadata does not authorize ordinary startup. A damaged or
unknown native journal blocks further native upgrades while remaining available
for explicit operator recovery. Ordinary startup still validates its FHS ownership
and refuses incomplete FHS updates.

`~/.ww-installation.lock` serializes installation mutation. FHS writers acquire
that `MutationLock` first, then an exclusive `~/.ww-fhs.lock` guard. Startup takes
only a shared FHS guard when any local source overlaps the managed FHS. The local
capture worker owns the guard until its source descriptors close, including
when its asynchronous caller is cancelled. The guard is released before network
publication and is never held throughout Host execution.

The FHS lock contains no lease state or authoritative journal. Native replacement
holds `MutationLock` without taking the FHS writer guard. Its restarted Host can
therefore capture the unchanged FHS. Do not unlink lock files to bypass contention.

## Independent release authentication

Select a release with `--release CID` and independently provisioned public keys:

```sh
ww upgrade --release CID --trusted-release-keys /etc/wetware/release-keys --timeout-secs 300
ww upgrade --release CID --check
ww upgrade --rollback --timeout-secs 300
```

Channel upgrades default to 300 seconds. Changed explicit CID upgrades, rollback, recovery,
and baseline repair require a positive `--timeout-secs`. Exact-artifact no-ops and
checks do not require a restart budget. Checks can download and stage
candidate bytes in temporary storage but do not replace installed software.
Without `--release`, upgrade reads the IPNS identity from `--release-ipns NAME`,
`WW_RELEASE_IPNS`, or `~/.ww/release-ipns`, in that order. Channel checks persist authenticated freshness
floors in `~/.ww/release-consumer`; explicit `--release` / `--release-cid` selection
does not change those floors. See [release discovery configuration](installation.md#separate-software-and-service-operations).

Signed release proofs bind the manifest, descriptor, transport root, target,
exact executable digest, and size. Downloaded keys cannot establish trust.
Versions, source revisions, paths, ownership hashes, and manager PIDs do not
substitute for authenticated release identity. Retained public-key evidence and
signed proofs authenticate the exact current and previous generations during
offline rollback and recovery. New candidates use independently supplied trust.

Automatic channel discovery authenticates the selected release and persists
consumer freshness floors. Explicit historic release selection does not lower a
consumer freshness floor. Same-version releases with different authenticated
executable bytes are changed upgrades. Identical executable bytes are a no-op
and preserve
accepted provenance, even when another signed envelope contains those bytes.

## Durable records

| Path under `~/.ww` | Responsibility |
|---|---|
| `bin/ww` | Installed native executable |
| `bin/.ww-host-upgrade/` | Verified staged/retained executables, signed proofs, repair archives |
| `host-upgrade.json` | The single version-3 native transaction or baseline-repair journal |
| `host-upgrade-retained.json` | Current and one previous authenticated generation |
| `installation.json` | Local software ownership receipt; not release authority |
| `installed-release.json` | Compact untrusted release locator |
| `uninstalled-native-retention-<digest>.json` | Preserved inactive native metadata after uninstall |

Active retention selects current and one previous generation. Physical historical
executables and proofs remain preserved for operator recovery; disk use can grow
across upgrades. No automatic garbage collector removes those files.

Records are bounded to 64 KiB. Signed proof envelopes have a separate 8 MiB
bound and retain each release-verifier bound. Writes sync temporary file bytes,
rename the file, then sync the parent directory. Cross-directory moves sync both
parents. Recovery validates the recorded before/after tuple; journal removal
occurs last. The metadata files do not change simultaneously.

Fresh signed installation completes its ownership receipt and software before
retaining native proof through a metadata transaction. Existing installations
without native provenance require explicit authenticated baseline repair before
a changed upgrade. Interrupted software installation still uses its incomplete
ownership receipt and exact-package retry. An interruption before native
initialization can require baseline repair after software installation completes.

Exact-byte reinstall preserves accepted native provenance. Uninstall durably
archives active native retention before detaching that record. It preserves
retained executable files, signed proofs, private state, and recovery evidence.
A later fresh installation can establish its own authenticated generation.

## Managed stop, restart, and readiness

The GNU ARM64 adapter reads effective systemd configuration, including the loaded
unit, drop-ins, arguments, working directory, and environment. It supports a
constrained direct `simple`/`exec` service for the installed executable. Unsupported
indirection, activation, or namespace settings refuse before replacement.
Configuration must remain unchanged during the transaction. The adapter requires
the service to invoke `ww boot`. A rollback executable that only accepts
`ww run` cannot start under this configuration.

A running service requires a fixed loopback admin address. The adapter uses the
existing `/readyz` endpoint. `--with-http-admin off`, a non-loopback address, or an
indeterminate endpoint refuses automatic replacement of a running service before
transaction mutation. Ordinary Host startup may still disable the admin listener.

The adapter requests bounded manager stop, confirms the observed old process
exited, and confirms the service is stopped before replacement. Restart uses the
existing service definition. Process observation compares the manager's process
and `/proc/PID/exe` file identity with the installed executable. It does not hash
the running executable repeatedly or exchange a parent/child authentication
protocol. `/readyz` must return HTTP 200 while manager observations remain stable.
The coordinator checks the ready process again around metadata commit.

The ARM64 macOS adapter targets the login user's GUI domain and the
`io.wetware.ww` LaunchAgent. It requires the generated `ww boot` plist and
its registration receipt. For a running Host, launchd must report the owned
definition and executable. The adapter uses `bootout` to cancel KeepAlive and
`bootstrap` to start the same definition after replacement. The adapter
preserves login enablement. It checks the PID and process start time, the
mapped executable's device and inode, and ownership of the loopback TCP
connection used for `/readyz`. A stopped installation retains its owned plist
with the job absent from the GUI domain.

The qualified running configuration uses explicit `launchctl bootstrap`. On
macOS 26.6.2, a later GUI login can load the same plist with the additional
`managed LWCR` and `has LWCR` code-requirement properties. The adapter refuses
that loaded configuration. Restoring a job with those requirements across
`bootout` and `bootstrap` remains unqualified.

An originally stopped service remains stopped and reports `live_ready: false`.
A successful file restoration does not establish service readiness. A running
service's readiness failure triggers one bounded attempt to restore the
authenticated previous generation. The upgrade still returns its original error.
If original executable metadata is unavailable or cannot be applied, recovery
preserves the journal before requesting a service stop. Other rollback failures
after startup retain the bounded attempt to stop the service for explicit recovery.

## Recovery and explicit repair

### Recover an ARM64 macOS LaunchAgent after a failed restart

If the CLI reports that it restored the previous generation, verify the
original service disposition. In the login user's GUI domain, use
`launchctl print "gui/$(id -u)/io.wetware.ww"` to inspect the job. For an
originally running Host, check its configured loopback `/readyz` endpoint.
For an originally stopped Host, verify that the job remains unloaded and
that `launchctl print-disabled "gui/$(id -u)"` shows the original enablement.

If the CLI reports incomplete rollback, preserve `~/.ww/host-upgrade.json`,
the installation receipt, and the retained proofs and executables. Automatic
cleanup has a separate 30-second budget. A larger initial upgrade timeout
does not extend that budget. From the installation owner's GUI login, use
the CID and independently trusted keyring for the authenticated recovery
executable. The qualification run used a 300-second explicit recovery budget.

```sh
"$HOME/.ww/bin/ww" upgrade --recover-only --release "$RECOVERY_EXECUTABLE_CID" \
  --trusted-release-keys "$RECOVERY_KEYRING" --timeout-secs 300 --json
```

Recovery verifies the executable against the pending transaction. If recovery
reports a different definition, unknown loaded properties, or a receipt
mismatch, preserve the job and investigate the discrepancy. A system
LaunchDaemon, an Intel Mac, and a login-loaded job with additional LWCR
requirements are outside this procedure. Do not unload a job to discard a
required code policy. Where the operator has independently verified ownership
and explicitly chooses the qualified bootstrap profile, the operator can
boot out that GUI job and retry recovery with the journal intact. Recovery
uses the recorded running or stopped disposition. Verify the resulting
disposition and the removal of the pending journal.

### Journal phases

A normal invocation with a pending recognized journal recovers that recorded
transaction before considering new selection. Recovery aborts untouched staging,
restores authenticated retained bytes, or finishes terminal metadata cleanup as
appropriate. A terminal cleanup does not initiate another restart or claim new
readiness. Corrupt or missing rollback bytes/proofs cause refusal and preserve
evidence.

If the updater leaves a `Staging` or `Ready` journal without stop intent,
explicit recovery verifies the original executable, signed proof, receipt,
locator, and retention record.
For a previously running service, recovery checks the effective configuration,
running executable, and loopback readiness. The PID may change between the
interruption and recovery. An unready Host or changed configuration leaves the
journal pending. For a previously stopped service, recovery requires the original
stopped snapshot. Early recovery clears the journal without starting or stopping
the service or selecting a release.

At `Replacing`, the journal records a confirmed service stop. The receipt,
locator and retention must still identify the original Host A. The updater
renames the staged candidate B onto `bin/ww`, syncs `bin/`, then syncs
`bin/.ww-host-upgrade/`. Only then does the updater record `Installed`.

If the updater exits immediately after the rename, the installed path exposes B
and the source name `replacement` is absent. Run
`ww upgrade --timeout-secs 300` while the journal is pending. Recovery checks
the installed bytes against the recorded generations. If B is installed,
recovery verifies B's retained signed proof and requires the source name to
be absent. Recovery authenticates cached A against its retained proof and
installation receipt before requesting a service stop. Recovery restores A and
starts it only if the journal records an originally running service.

The signed release identifies executable bytes. The installation owner controls
local permissions. Under the mutation lock, the updater reads the UID, GID and
mode from the open A inode whose bytes it verifies for retention. It records
those values in the private journal and applies them to the retained A inode.
The Host must belong to the effective user and allow owner read and execute.
Group or other write access and special mode bits are unsupported.

Before stopping the service, the updater prepares the replacement inode with
the recorded group and mode. Recovery checks the retained inode against the
journal, prepares a private copy of A, applies and verifies its permissions,
and syncs the copy before requesting a stop. The rename installs the prepared
inode. Recovery checks the restored bytes, UID, GID and mode before journal
cleanup. A caller that can no longer assign the recorded group must regain
that authority before retrying.

Older V3 journals can lack this local metadata. A recovery that needs to
restore A or confirm a completed restoration leaves such a journal pending.
An older Host that cannot read the extended journal requires a compatible,
authenticated recovery executable.

A process exit leaves the kernel and filesystem cache running. The executable
rename becomes visible before either parent-directory sync. Persistence of both
directory entries after sudden storage power loss remains unqualified. Preserve
the pending journal if the observed files fail recovery checks.

For a damaged installed executable, the authenticated shell recovery entrypoint
can stage and run a selected recovery Host:

```sh
sh scripts/install.sh --recover --release RECOVERY_EXECUTABLE_CID --timeout-secs 300
```

The selected release must authenticate the helper's exact executable bytes and
match a generation recorded by the recognized transaction. The helper does not
fabricate provenance or turn recovery into fresh installation. Historical V1
recovery remains restricted to its recorded exact generations. Descriptor CIDs
are not treated as transport roots. Unknown versions, including unpublished V2
protocol records, require explicit repair.

When native metadata is damaged but installed executable bytes are valid, use:

```sh
ww upgrade --repair-baseline --release INSTALLED_CID --timeout-secs 300
# Add only when historical rollback cannot be authenticated:
ww upgrade --repair-baseline --release INSTALLED_CID --timeout-secs 300 --acknowledge-missing-rollback
```

Repair independently authenticates the selected installed bytes and validates the
complete FHS ownership receipt. It archives damaged records before superseding
them and retains existing artifacts. A valid known transaction must use its
normal recovery path; baseline repair cannot discard its obligations. Missing
historical rollback requires explicit acknowledgement and is reported as
unavailable. Repair leaves executable bytes and service state unchanged and
reports no new readiness. Later upgrades retain the newly authenticated current
executable as their rollback source.

If executable bytes or FHS ownership cannot be verified, restore verified bytes
or ownership evidence explicitly before repair. Preserving a damaged journal
never makes its unverified bytes an authenticated release. Manual startup of an
otherwise valid Host remains independent of native journal integrity.

## Failed starts on systemd

New GNU ARM64 Linux registrations use the following unit settings.

```ini
[Unit]
StartLimitIntervalSec=infinity
StartLimitBurst=3

[Service]
Restart=on-failure
RestartSec=5
```

The generated unit permits one initial start and at most two automatic retries
per budget. An explicit upgrade of a running service resets only `ww.service`
after installing the authenticated candidate and before requesting its start.
Systemd charges **every** start, including successful and manual starts. Time
and a successful readiness check do not replenish the budget.

The earlier unit relied on manager defaults. With five starts allowed in ten
seconds and five seconds between retries, systemd could never exhaust the burst.
A finite interval also permits a slow-failing Host to outlive the window. The infinite interval bounds executions regardless of startup duration.

For an existing unit, configure the limits in a `[Unit]` drop-in and run
`systemctl --user daemon-reload` before starting a new upgrade. The coordinator
checks the effective settings before staging and again before requesting a stop.
The interval must be infinite and the burst must be one through three. This
requirement also applies to `Restart=no` because other units can request a start.
The unit must use
`CollectMode=inactive`. Start-limit, failure, success, and job-timeout actions must
all be `none`. A successful stop can otherwise terminate the user manager.
Preflight also refuses `OnFailure=` and `OnSuccess=` handlers and services
that uphold `ww.service`.
Wetware leaves the existing unit and drop-ins under operator control.
When upgrading from an older CLI, configure the unit first. Only the patched
coordinator enforces this preflight check.
Recover a pending journal **before** editing the unit. Recovery checks the
configuration recorded by the original transaction.

### Inspect exhaustion and recover

If the updater exits after starting B, systemd can exhaust the budget while
the journal still records `Starting`. Inspect the unit and its systemd journal.

```sh
systemctl --user show ww.service -p ActiveState -p SubState -p Result -p MainPID -p NRestarts
journalctl --user -u ww.service
```

At exhaustion the unit is `failed`, with `MainPID=0` and no pending restart.
Systemd can retain the original failure in `Result`. The systemd journal records the
refused start. `NRestarts` can include the rejected job, so count distinct
process starts to measure executions. On qualified Debian systemd, the loaded
unit retains the budget across `daemon-reload` and `daemon-reexec`. A direct
`restart` on the exhausted unit cannot start B.

While the native journal is pending, run `ww upgrade --timeout-secs 300`
for explicit recovery. Systemd has no release-selection or rollback authority.
Recovery authenticates retained A, restores A, resets only `ww.service`, and
starts A if the journal records a previously running service. Recovery verifies
the recorded disposition before clearing the journal. A surviving updater
still has its original bounded recovery attempt.

Outside a pending transaction, an operator can grant a fresh budget with
`systemctl --user reset-failed ww.service` and then request a start. A reset
alone launches no process. The count belongs to the loaded unit. Unloading the
unit or starting a fresh user manager also clears the count. An enabled unit
can therefore receive another budget at the next boot or user-manager startup.
The native journal and retained generation remain on disk independently of
that counter. Repeated manager destruction and storage power loss are outside
the qualified bound.

For the receipt-owned ARM64 macOS LaunchAgent, follow the
[LaunchAgent recovery procedure](#recover-an-arm64-macos-launchagent-after-a-failed-restart).
