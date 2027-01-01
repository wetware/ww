# Installation and recovery

The canonical installation command is:

```sh
curl -fsSL https://wetware.run/install.sh | sh
```

The HTTPS endpoint redirects to a reviewed, immutable installer script. With
no arguments the installer discovers the published release through signed IPNS.
The [first Host tutorial](tutorials/first-host.md) walks through installation
and foreground startup. The published installer requires a configured Kubo CLI
and running daemon, Python 3, and OpenSSL 3.x or 4.x. The R3 preview bootstrap is
Python-free and supports an explicit Kubo API endpoint without a local CLI as
described below. Use Kubo 0.40.0 or newer; the walkthrough uses 0.43.1 on
GNU/Linux and 0.43.2 on ARM64 macOS. On macOS, check `openssl version` if the
system provides LibreSSL. When selected, the R1 Linux verifier requires glibc
2.39 on ARM64 and glibc 2.38 on x86-64.

The installer fetches the signed record for the fixed `ww-release` IPNS
identity with `ipfs name get`. Local Kubo inspects the signature and validity
against that identity. Only a direct immutable release CID is eligible.
To select a known CID during a discovery outage, run:

```sh
sh scripts/install.sh --release "$RELEASE_CID" --trusted-release-keys /trusted/path/release-keys
```

For automatic bootstrap, the installer uses the keyring selected by
`--trusted-release-keys`, then a provisioned `/etc/wetware/release-keys`.
Only when neither is configured does it stage the embedded R1 public key in
its temporary directory. A configured keyring that fails verification stops
installation. Explicit CID, recovery, and manifest-only modes require a
provisioned keyring. See [release authentication](release-authentication.md).

A first-time installer can receive an older, still-valid IPNS record. A valid
signature and expiry check cannot prove that the record selects the globally
latest release. Shell installation creates no IPNS or release sequence floor.
If `~/.ww/release-consumer` exists, use native discovery to enforce its floors.

The shell authenticates the manifest, binds it to the requested transport root,
and verifies SHA-256 for the staged Host and each declared FHS file. When the
root links a release descriptor, the shell authenticates its binding and uses
the selected artifacts' sizes as exact streaming limits. Automatic installation
also checks the descriptor channel. The HTTPS installer independently pins the
verifier's immutable root, executable size, and SHA-256 for each platform. The
published v0.2.0 root selects its pinned R2 Host. Other legacy roots use the R1
verifier. Schema 2 requires separate inventory verifier pins. Missing pins
stop installation before execution. The selected verifier runs `ww install --release`
to authenticate the typed descriptor, verify the Host and FHS bytes, and check
kernel compatibility before writing the installation. Host readiness is checked
during `ww boot` after PID0 initialization. The installer finishes by running
`ww --version` and reporting the full installed release CID.

The shell hands the authenticated package to `ww install`. Installation writes
`~/.ww/bin/ww`, `~/.ww/fhs/boot/kernel.wasm`, `~/.ww/fhs/boot/auth.wasm`,
`~/.ww/fhs/boot/discovery.wasm`, `~/.ww/fhs/bin/status.wasm`, any signed welcome
file, and a private ownership receipt. It creates `~/.ww/identity` only for a
fresh installation. Existing valid identity remains unchanged; malformed
identity or missing identity in a recorded installation causes refusal.

The R3 preview bootstrap is Python-free. Before release discovery it requires
OpenSSL 3.x or 4.x with Ed25519 verification and curl 8.4 or newer. The curl
minimum enforces a streaming size limit while response length is unknown. A
failed prerequisite prints a specific fix and rerun instruction without fetching
release content or executing a verifier. The bootstrap never edits shell files
automatically.

When `IPFS_API` is set, the preview bootstrap treats it as an explicit
alternative Kubo API endpoint. It does not require a local `ipfs` CLI and does
not install, initialize or start local Kubo while `IPFS_API` is set. It checks
the bounded endpoint identity, version and required API command tree, and fails
without mutating local Kubo state if the endpoint is unavailable, unauthorized
or incompatible.

Without `IPFS_API`, the bootstrap detects the `ipfs` CLI on `PATH` (or the
Homebrew `kubo` prefix) and reuses a compatible Kubo 0.40.0 or newer installation.
Compatibility requires the `ipfs name get`, `ipfs name inspect`, `ipfs init`,
`ipfs daemon`, `ipfs cat` and `ipfs block get` commands, plus a healthy API
answering `id`, `version` and the required command tree. It resolves the local
API from the standard `IPFS_PATH` repository `api` file or configured
`Addresses.API` (default `http://127.0.0.1:5001`).

### Assisted Kubo setup

When Kubo is missing, uninitialized or stopped, the preview bootstrap offers
consent-gated assistance in an eligible foreground terminal:

- On macOS with Homebrew, it offers `brew install kubo` with
  `HOMEBREW_NO_AUTO_UPDATE=1` and `HOMEBREW_NO_INSTALL_CLEANUP=1`.
- On Arch Linux with the official `kubo` package available in pacman's sync
  database, it offers `pacman -S --needed --noconfirm kubo` (using `sudo` when
  not root).
- For an initialized repository at the selected `IPFS_PATH` with a stopped
  daemon, it offers `ipfs daemon --migrate=false` and waits for bounded API
  readiness. The migration flag and closed stdin prevent an unattended
  repository migration prompt. The started daemon remains running and its PID is
  reported.
- For an uninitialized repository, it offers `ipfs init` before offering to
  start the daemon.
- Without a supported package manager or package, it prints manual instructions
  including the official Kubo installation guide and the `IPFS_API` alternative.

Each action prints its exact command and asks `[y/N]`. Only a completed
affirmative `y` or `yes` line authorizes the action. Declining, EOF, invalid
input or a noninteractive session leaves state unchanged. The installer
does not silently upgrade an incompatible Kubo, add a package-manager
repository, migrate or rewrite repository state, or change standard Kubo
configuration. Debian and Ubuntu base repositories do not provide a Kubo
package; Ubuntu PPA and Fedora COPR packages require adding a third-party
repository and remain manual. Alpine's packaged Kubo 0.39.0 is below the required
minimum. Install Kubo 0.40.0 or newer manually when no supported package manager
is available.

For unattended operation, authorize only the specific actions required with
`WW_KUBO_INSTALL=1`, `WW_KUBO_INIT=1` or `WW_KUBO_START=1` on the receiving side
of the pipeline. Setting an action variable to `0` explicitly declines it; an
invalid value fails closed. Without the relevant authorization, a noninteractive
run exits nonzero with actionable diagnostics before fetching a verifier or
release content.

This consent-gated assistance supersedes #1024's earlier prohibition on
initialization and daemon startup while preserving its failure-before-fetch,
explicit-config and non-mutating default rules. It uses the standard local Kubo
administration endpoint and does not change the trusted-local administration
boundary tracked by #933.

The R3 preview bootstrap offers optional OS PATH setup when you run the
installer in an eligible foreground terminal. Before asking
`Add Wetware to your shell PATH? [Y/n]`, it shows the exact startup file and
the proposed addition. Press Enter or type `y`/`yes` as a completed line to
accept. Type `n`/`no` to decline. Explicit refusal leaves files untouched;
unterminated or partial input, EOF, interruption, timeout and invalid responses
never authorize modification. The prompt closes after 15 seconds without
accepting.

The installer uses `~/.zshrc` for `/bin/zsh` when `ZDOTDIR` is unset,
and `~/.bashrc` for `/bin/bash` on Linux. Missing startup files are created
privately (mode `0600`). Existing files are appended only when they are eligible
regular files owned by the user; their contents, ownership, permissions and
inode are preserved. Unsafe files are left untouched. Bash login shells use
`~/.bashrc` only if their login configuration sources it. Other shell
configurations and declined or unsupported setups receive manual instructions.

To skip the R3 prompt, set `WW_CONFIGURE_PATH=0` on the receiving side
of the pipeline (`| WW_CONFIGURE_PATH=0 sh`). `WW_CONFIGURE_PATH=1` remains
accepted. CI and noninteractive sessions never modify shell profiles. This
OS PATH setup never configures `WW_PATH`; command search remains independent.

After accepting, open a new terminal and run `ww --version` and `ww boot`.
If PATH setup is unavailable or you decline, run the installed binary directly.

```sh
~/.ww/bin/ww --version
~/.ww/bin/ww boot
```

For manual PATH setup in Bash or Zsh, add
`export PATH="$HOME/.ww/bin:$PATH"` to the startup file your terminal reads.
For other shells, use the shell's syntax to add `~/.ww/bin` to PATH.

The installer creates one persistent Ed25519 identity at `~/.ww/identity` in a
private file with mode 0600. Repeat installation preserves it; a malformed
identity or a missing identity in a recorded installation causes refusal rather
than replacement.

The signed FHS installs the bundled owner authorization policy at
`~/.ww/fhs/boot/auth.wasm` and the discovery Cell at
`~/.ww/fhs/boot/discovery.wasm`. On a fresh personal installation, `ww boot`
activates that policy and the local user Terminal admits `~/.ww/identity`
without manual enrollment, authorization grants, environment configuration or
Host pin settings. Discovery is enabled by default when the effective FHS
includes its component and the Host supplies discovery capabilities; an
effective whiteout or `--discover off` / `WW_DISCOVER=off` disables it without
changing the installed image. `ww auth` and `ww run` authenticate to the local
Host on loopback TCP port 2025 by default. Existing identities, private keys,
operator policies and application data are preserved. A custom or incompatible
installed policy is never silently replaced.

New packages also install `~/.ww/fhs/bin/welcome.wasm` when the signed descriptor
declares it. The published v0.2.0 baseline omits the bundled policy and welcome
files and its Host cannot read the extended descriptor. The shell installer
needs an independently reviewed compatible verifier before a new package can be
selected publicly.

Installation does not register a daemon, create `etc/ns/ww`, import a standard
namespace, or publish a name. Existing namespace and service configuration
remains unchanged. Private identity, keys,
IPNS records, watermarks, caches, logs, and application data stay outside the FHS.

`ww install --release <CID>` authenticates an immutable release through the
shared release descriptor and installs its selected platform Host and FHS.
The native CLI uses `--trusted-release-keys`, then `~/.ww/release-keys`, then
`/etc/wetware/release-keys`. An invalid local keyring fails authentication.
`--check` validates without installing; `--json` prints one versioned result.

The shell stages bytes with the configured `ipfs` CLI. Native installation and
recovery use the Kubo HTTP endpoint selected by `--ipfs-url`, then `IPFS_API`,
then `~/.ww/release-ipfs-url`, then `http://localhost:5001`. During shell installation or recovery, a temporary
loopback listener forwards native release reads to that endpoint. This also applies
the deadlines to the independently pinned verifier. Configure the shell's
`ipfs` CLI separately when using a nondefault Kubo:

```sh
# First configure the ipfs CLI to reach the intended Kubo daemon.
sh scripts/install.sh --release <CID> --ipfs-url http://127.0.0.1:55001
```

Each shell Kubo transfer has five minutes to finish and 30 seconds to make
progress. The native installer also limits the combined metadata and artifact
download to five minutes. The shell checks each chunk before writing it to its
private staging directory. The Host ceiling is 1 GiB. Each FHS component has a
256 MiB ceiling. A smaller authenticated size takes precedence. An interrupted
transfer stops its worker and the shell removes the staging directory.

## Find `ww` on PATH

After a successful installation, `scripts/install.sh` checks whether `~/.ww/bin` is
on `PATH`. If the directory is missing, an interactive installation can offer
to update a startup file for your shell. The prompt reads from the controlling
terminal, including when the script arrives through a pipe. Press Enter to
decline. The prompt requires a foreground job started by a shell with job
control. A 15-second timeout or end of input also declines. Set
`WW_NONINTERACTIVE=1` to suppress the prompt in automation.

| Shell | Startup file for future sessions |
|---|---|
| Zsh | `.zshrc` under `ZDOTDIR`, or under your home directory by default. |
| Bash | On macOS, the first existing login file among `~/.bash_profile`, `~/.bash_login`, and `~/.profile`, or a new `~/.bash_profile` if none exists. On Linux, `~/.bashrc` for interactive shells. |
| Fish | `fish/conf.d/ww-path.fish` under `XDG_CONFIG_HOME`, which defaults to `~/.config`. |
| Ksh | An existing `.kshrc`, `kshrc`, or `.mkshrc` selected by a literal absolute `ENV` path under your home directory. Paths with shell syntax require manual setup. |
| POSIX sh, Dash, BusyBox Ash | Manual. The startup file depends on how the shell starts and how the system configures it. |
| Csh, Tcsh | BSD Csh uses `~/.cshrc`. Tcsh, including a `csh` linked to Tcsh, prefers an existing `~/.tcshrc` and otherwise reads `~/.cshrc`. When the installer cannot identify the `csh` implementation, it prints manual instructions. |
| Nushell | Manual. Run `$nu.config-path` to locate the active configuration file. |

The installer shows the proposed destination before asking for consent.
Automatic edits require a destination under your home directory. If the installer
declines a destination, use the printed command in your shell. Use
`~/.ww/bin/ww boot` in the current shell to start the installed Host. After a
PATH edit, open a new terminal to use `ww boot`.

## Separate software and service operations

| Command | Effect |
|---|---|
| `ww install --release <CID>` | Create the authenticated Host/FHS package and separate identities, or repair the exact recorded package. No service registration or publication. |
| `ww image upgrade [--release <CID>]` | Authenticate and update only the owned baseline FHS. No Host replacement or restart. |
| `ww upgrade --release <CID>` | Authenticate native selection through `UpgradeCoordinator`; changed operations require an explicit timeout and supported managed service. |
| `ww upgrade` | Resolve the configured release IPNS identity, authenticate selection and persist freshness floors, then use the same native coordinator. |
| `ww upgrade --rollback` | Restore the authenticated retained native generation through the same coordinator. |
| `ww uninstall` | Remove owned software and daemon registration; preserve user state and recovery evidence. |
| `ww daemon install [BOOT OPTIONS] [MOUNT...]` | Register a disabled service using existing identity and startup paths. No image import or identity generation. |
| `ww daemon uninstall` | Stop/unload, disable, verify, back up configuration, then remove owned registration. |

`perform` and all four former subcommands are removed without aliases. There is
no top-level `update`. Deployment following remains `boot --stem ADDR --chain-id ID` or
`boot --ipns-stem`; publishers retain authority to advance those sources.

For a test installation, provision the independent public keyring at
`~/.ww/release-keys` and the expected `ww-release` IPNS name at `~/.ww/release-ipns`
before running `ww install --release <CID>`. Keep these files outside the FHS.
Obtain both from the test authority independently of the release content.

`ww image upgrade` and `ww upgrade` use the same authenticated channel.
`--release-ipns <NAME>` overrides `WW_RELEASE_IPNS`, which overrides the installed
name. `--trusted-release-keys` overrides the installed keyring.

For native release commands, each flag overrides its environment variable.
Each environment variable overrides the corresponding file under `~/.ww`.
Store one HTTP or HTTPS base URL per file. These settings apply only to
release downloads and discovery. Kubo must expose Routing V1 for discovery.

| Purpose | Flag | Environment | File | Default |
|---|---|---|---|---|
| Release content | `--ipfs-url` | `IPFS_API` | `release-ipfs-url` | `http://localhost:5001` |
| Signed IPNS record | `--ipns-routing-url` | `IPFS_ROUTING_API` | `release-ipns-routing-url` | `http://localhost:8080` |

`ww image upgrade --check` previews FHS changes without installing files.
`ww upgrade --check` verifies the native binary without replacing the Host or
starting services. Both commands, including checks, can advance the shared `Consumer` watermark
in the private `~/.ww/release-consumer` directory. Both IPNS and signed-release
sequence floors survive process restarts, expiry, and artifact-download failures.
Discovery accepts authenticated observations under those floors; it cannot prove
the globally latest release. There is no background polling or automatic upgrade.

`--release-cid <CID>` aliases `--release <CID>` for deliberate immutable selection,
including historical releases. Explicit selection bypasses discovery without
opening or lowering the channel watermark. Recovery and baseline repair continue
to require explicit immutable selection. Changing the configured IPNS identity
selects a different trust identity with its own watermark; do not use identity
changes or watermark deletion to recover an old release. Use explicit CID selection.

Register a service separately, then use the native service manager to start it.
See the [CLI reference](cli.md#ww-daemon) for startup command requirements and limits on older service definitions.

Installation and registration do not start the Host or enable login activation.
For Linux:

```sh
ww daemon install
systemctl --user start ww.service
ww healthcheck --ready
# Optional login activation:
systemctl --user enable ww.service
```

Generated Linux units use the user manager's resolved home as their working
directory. Custom settings remain unchanged. Automatic native replacement requires
supported GNU ARM64 systemd configuration and a fixed loopback `/readyz` endpoint.
No stopped startup admission or private readiness protocol is required.

On macOS, use the logged-in GUI domain:

```sh
ww daemon install
launchctl enable "gui/$(id -u)/io.wetware.ww"
launchctl bootstrap "gui/$(id -u)" "$HOME/Library/LaunchAgents/io.wetware.ww.plist"
ww healthcheck --ready
```

The CLI registers a per-user LaunchAgent in the GUI domain for the effective
UID. Changing `HOME` alone still targets the same launchd domain. Use a
disposable GUI login for service registration tests. System LaunchDaemons in
`/Library/LaunchDaemons` are outside the CLI's lifecycle contract.

On macOS, the operator can start and restart the registered Host. Check
`/readyz` after each start. On ARM64, `ww upgrade` can replace the Host in a receipt-owned LaunchAgent.
See [native platform requirements](native-upgrades.md#managed-stop-restart-and-readiness).

## Existing files and recovery

`install` refuses a different existing native artifact and directs the operator
to `upgrade`. It refuses a different FHS package and directs the operator to
`image upgrade`. Re-running a newer shell installer cannot bypass these checks.
Same-artifact repair can restore missing owned software; unknown collisions,
symlinks, and altered owned files cause refusal. Unknown FHS files remain intact.
Select the recorded package with `ww install --release <RECORDED_ROOT>` or rerun
its signed shell bootstrap. Exact-byte reinstall preserves accepted native
provenance. Existing installations without native proof need explicit baseline
repair before a changed upgrade.

Version-2 `installation.json` names executable and FHS ownership separately.
It retains legacy namespace/service hashes as provenance. Complete version-1
receipts migrate under the installation lock, with `installation-v1.json` kept
as a backup. Incomplete version-1 receipts require the exact recorded package
and original identity; missing legacy artifacts must be restored before migration.
No migration rewrites namespace or service bytes.

Fresh installation uses atomic file replacement plus an incomplete receipt.
The complete installation is not one atomic filesystem operation. Rerun the
same package to recover an interrupted installation. Managed startup rejects
incomplete ownership and pending FHS updates.

`image upgrade` runs with the installed Host so production static validation uses
that Host's engine. The signed manifest and deployment descriptor must list
the same FHS paths and SHA-256 digests. The Host verifies every selected file
before it stages the update. A release can add `bin/welcome.wasm` to a
kernel and status baseline without replacing the Host. An installed
`/boot/auth.wasm` policy is preserved: an image upgrade fails closed when the
selected release adds, omits or changes that policy, preserving existing state
for explicit migration. An unmanaged file at a new path blocks the update, even
if its bytes match. Selecting a legacy release removes only a receipt-owned copy
of `bin/welcome.wasm`.

The Host retains both complete baseline generations under `.fhs-recovery/`
and records `image-update.json` before changing any managed file.
Startup holds a shared `~/.ww-fhs.lock` guard through local baseline capture.
FHS writers acquire `MutationLock` before the exclusive FHS guard. A running Host
keeps its previously captured baseline without holding either lock.

After interruption, repeat `ww image upgrade`. Recovery finishes the recorded
target when retained bytes verify, otherwise restores the retained previous
baseline. Recovery never selects another release in the same invocation. If
neither generation is available, startup stays closed and recovery evidence
remains. Unknown changed files cause refusal. Namespace configuration and signed
state are never part of FHS rollback. `image-update-retained.json` identifies the
retained transaction after completion.

The result reports BLAKE3 hashes in `previous_fhs` and `fhs`. Each includes
`kernel_blake3` and `status_blake3`. Only generations that own the welcome
Cell include `welcome_blake3`. The `files_blake3` map lists additional FHS files.
If recovery restores the previous generation without a recorded release CID,
`release` is null; the exact selected hashes still identify the restored bytes.

The result names `~/.ww/fhs` and reports activation as false. Namespace or CLI
overlays can shadow changed baseline paths. Existing namespace configuration,
including legacy `etc/ns/ww` publication targets, remains unchanged. A custom
`WW_FHS_ROOT` or service baseline remains an external packaging responsibility.
Activate the managed baseline with a separate start or restart when intended.

All software and registration mutations share `~/.ww-installation.lock`.
Competing operations refuse. Keep the lock inode in place; the lock can remain
after a refused preflight. Pending Host recovery blocks FHS, install, and removal
operations; pending FHS recovery blocks native upgrade and managed startup.

`uninstall` never recursively removes `~/.ww`. It verifies software ownership,
removes owned service registration with checked lifecycle results, and deletes
only the executable and receipt-owned FHS files. Service removal retains an exact configuration
backup. Stop/unload failure preserves registration. The shell uninstaller only
delegates to the installed `ww uninstall`; it has no separate purge behavior.

For a pending Host transaction whose installed executable cannot launch, use:

```sh
sh scripts/install.sh --recover --timeout-secs N
sh scripts/install.sh --recover --release <RECORDED_RELEASE_CID> --timeout-secs N
```

Recovery requires an existing `host-upgrade.json`. The default locator is the
untrusted `installed-release.json`; supply the exact recorded release explicitly
when that locator is unavailable. The shell binds the authenticated manifest to
the requested root and verifies the Host bytes before invoking the native
recovery-only entry point. The native entry point
holds the installation lock, reauthenticates the typed release, verifies its own
executable bytes, and matches the recorded generation before calling `UpgradeCoordinator::recover`.
It never falls through to fresh installation or new-release selection.

Native recovery requires a recorded managed-service transaction. To recover the
transaction, invoke the authenticated Host with `upgrade --recover-only`:

```sh
/path/to/authenticated/ww upgrade --recover-only --release <RECOVERY_EXECUTABLE_CID> \
  --timeout-secs N
```

The CID authenticates the executable running recovery; the journal selects the
restored generation. Use the installation's HOME and independent trust keys.
See the [explicit native recovery form](native-upgrades.md#recovery-and-explicit-repair).

Shell staging and native HTTP reauthentication use the separate endpoint scopes
described above. The recorded release must contain a Host
with this recovery entry point. Missing, incompatible, or unrelated artifacts
cause refusal. Recovery preserves the native operational gates below.

## Native replacement and recovery gates

Ordinary startup does not read native-upgrade journals or require admission.
A damaged journal blocks native replacement and remains available for explicit
repair. FHS capture takes a short shared guard; FHS writers take `MutationLock`
then the exclusive FHS guard. The capture worker releases its guard before
network publication and Host execution.

Channel upgrades default to 300 seconds. Override this budget with
`--timeout-secs N`. Changed explicit-CID upgrades, rollback, recovery, and repair require a positive
`--timeout-secs N`. `UpgradeCoordinator` retains independent signed release proofs,
exact staged and rollback bytes, durable before/after records, and journal-last
cleanup. Managed replacement supports GNU ARM64 Linux/systemd and ARM64 macOS LaunchAgents.
A running service requires a fixed loopback `/readyz` endpoint. Unsupported
configuration refuses before mutation; custom configuration remains unchanged.

`ww upgrade --repair-baseline --release INSTALLED_CID --timeout-secs N` authenticates
current bytes and repairs damaged metadata without replacing the executable or
restarting the service. Missing historical rollback requires explicit
`--acknowledge-missing-rollback`. Repair preserves damaged evidence and never
invents signed provenance. Known valid transactions use ordinary recovery.

Automatic channel discovery still requires independently trusted channel
freshness. Explicit historic selection does not lower a freshness floor. See
[native replacement and recovery](native-upgrades.md) for trust, durability,
service observations, repair, and qualification limits. No operation authorizes
production activation or publication.

## Clean-account Linux qualification

Run [Linux clean-account qualification](linux-clean-account-qualification.md) to
rehearse PTY PATH consent, installed owner admission, systemd service
replacement, rollback and cross-account cache isolation in a disposable Linux
environment. The driver provisions and removes isolated accounts under `/home`
and leaves the operator installation unchanged.

## Install a local Host for development

Run `make install-dev` from the checkout with an existing managed installation
and a retained signed baseline. The target runs `make host` and installs the
local binary at `~/.ww/bin/ww`. It restarts a running Host and checks readiness.
A stopped Host stays stopped. Repeating the same build skips replacement.

The native transaction records the local revision and BLAKE3 digest in
`~/.ww/host-upgrade-retained.json`. It preserves the signed generations, FHS,
identity, configuration and channel freshness counters. The build needs no
release signature or publication. Run `ww upgrade` to return to an eligible
signed release, including the release you started from.

## Build and container contract

`make fhs` builds the components listed in `fhs-sources.json`, including
`boot/discovery.wasm` from `std/discovery/bin/discovery.wasm`, and stages
`target/fhs` through one validator. `make fhs-discovery` stages the same inputs
from the equivalent `std/discovery/fhs-sources.json` manifest under
`target/fhs-discovery/` with a separate inventory. The producer remaps
checkout, Cargo cache and pinned Rust sysroot paths so release WASM does not
embed builder-specific absolute paths.
`make package-check` verifies exact producer bytes and rejects invalid payloads.
A Host-only build (`cargo build --release --locked --bin ww`) requires no
staged kernel or status component. Release artifacts include the same
FHS next to each Host executable. Standard and std-only releases use Hosts from
the same workflow revision.

`make container-build` builds the canonical FHS before building the Host image.
For a direct `docker build -f Containerfile .` or `podman build`, first run
`make fhs`. The source recipe validates and packages these producer outputs;
it does not independently rebuild WASM. CI supplies the same validated outputs
to every distribution. Independent compiler runs across native platforms are
not assumed to produce identical bytes.

All three Containerfiles place the canonical FHS at
`/usr/share/wetware/kernel`, outside writable `HOME=/home/ww`. Runtime UID/GID
is `1000:1000`. An empty named HOME volume receives the image's owned home
structure. A bind-mounted HOME must supply writable directories with that
ownership. A read-only root also requires writable `/tmp` and HOME. All three
images set `WW_FHS_ROOT=/usr/share/wetware/kernel` and default to `boot`.
The configured FHS is the lowest composition layer, including after Stem updates.

## Installed startup

Run `ww image check` to validate installed/configured image composition and
PID0 static compatibility before startup. Use the service's `--fhs-root`,
`--namespace-root`, and `--ipfs-url` values when the service overrides defaults.
The check does not install or restart services. It can import content and retain
Kubo pins; see [image check](cli.md#ww-image-check). A passing check does not
replace runtime readiness checks.

Bare `ww boot` captures `~/.ww/fhs` once and never imports the invocation CWD.
Use `--fhs-root <directory>` or `WW_FHS_ROOT` for another baseline directory.
Explicit `ww boot .` captures the requested directory as a higher-priority overlay.
Generated services use installed-state startup and retain their explicit
`--namespace-root` and install-time `--ipfs-url`, including nondefault endpoints.

Every accepted epoch composes baseline, Stem head, namespace images, and CLI
operations in that order. The Host verifies and statically validates
`/boot/kernel.wasm` from the final effective root before launch. A valid image
without a kernel can inherit the baseline kernel. Invalid selected content
cannot trigger an embedded or previous-kernel fallback.

Runtime preparation does not modify the installation. Local edits take effect
only on a later Host invocation. Private identity and IPNS state remain outside
the captured FHS. The persistent Host PeerId remains unchanged across kernel
replacements.

<a id="team-reinstall-for-021"></a>

## Team reinstall after cutover

Use a fresh install after [cutover](release-publication.md#fresh-install-cutover).
The v0.2.0 Host cannot read descriptor schema 2. Do not use it to upgrade
in place.

1. Check for custom release keys and `~/.ww/release-consumer` first. If
   either exists, preserve the trust policy and freshness floors. Verify
   the intended CID against them before moving the home. Use explicit
   selection with the same trusted keyring and restore the consumer state
   before any subsequent discovery.
2. Stop foreground Hosts. Resolve pending transactions with the original
   Host. If you registered a daemon, run `~/.ww/bin/ww daemon uninstall`
   and verify the service stopped. Check for other processes using the
   same identity.
3. Back up the entire private home with its permissions. Verify the backup
   and record the Host Peer ID. Keep the backup private. Leave Kubo and
   the installation lock files in place. Move the old directory aside
   without overwriting an earlier backup.

   ```sh
   umask 077
   backup=$(mktemp -d "$HOME/ww-reinstall.XXXXXXXX") &&
     mv "$HOME/.ww" "$backup/previous"
   ```

4. Confirm the move succeeded. Restore the verified Host identity before
   installing. Keep its mode private. Skip this command for a new Host.

   ```sh
   mkdir -m 700 "$HOME/.ww" &&
     install -m 600 "$backup/previous/identity" "$HOME/.ww/identity"
   ```

   Preserve operator keys, alternate credentials, custom authorization policy
   and trusted Host settings in the private backup. Review their migration
   explicitly. Do not copy legacy `command-identity`, `command-host`,
   `command-recipient` or `welcome-grant.json` into a new R3 installation;
   those files are retired and carry no authority. Do not promote a legacy
   welcome grant's recipient to owner. If the intended owner or policy is
   unclear, stop before activation.

5. Run the public installer. Verify the release CID, version, readiness and
   intended Peer ID. Review private configuration and keys individually.
   Do not copy old binaries, image, receipts or journals into the new home.
   Before enabling services, verify the intended `/boot/auth.wasm` policy and
   identity-derived Host pin, authorized access and denial for an unrelated
   principal. Register services again only after verification.
6. On failure, stop the new Host and remove any new service registration.
   Move the failed installation aside and restore the old directory intact.
   Never run both installations with the same identity.
