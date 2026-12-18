# Welcome to Wetware

```console
$ ww run welcome

⚗️  Welcome to Wetware
────────────────────────────────────────────────────────────────────
Host Peer ID  12D3KooWMmoxZCyedxjHwQUDUM5Wfh4LHSjTqqjyamoLDwsm9D1c
Cell          welcome
Component     WASM · WASI Preview 3

✓  Your first command Cell ran successfully.

Website  https://wetware.run
Docs     https://docs.wetware.run
Issues   https://github.com/wetware/ww/issues

$ echo $?
0
```

The [welcome Cell](../../examples/welcome/src/lib.rs) reads the full Host
Peer ID from its `Membrane` and returns to the shell. Your Host will have a
different Peer ID. The Cell needs no input, filesystem access, or grants
beyond the standard command grant.

## Run the bundled welcome Cell

Use an installation with the named-command CLI, the matching kernel and
`~/.ww/fhs/bin/welcome.wasm`. Keep Kubo running. Stop any quickstart Host
that uses the same identity. Installation creates the Host identity but
leaves command access disabled. The [v0.2.0 quickstart](first-host.md)
predates named commands. For that release, use the [local file walkthrough](#get-the-demo-cell).

In terminal 1, create a separate recipient key once. Keep the key outside
the FHS. Save the printed **Verifying key** for future boots.

```sh
export PATH="$HOME/.ww/bin:$PATH"
ww keygen --output "$HOME/.ww/command-recipient"
```

Replace `HEX` with the 64 hex digits from **Verifying key**. Start the Host
with the grant. PID0 selects the bundled file without a mount.

```sh
WW_COMMAND_RECIPIENT=HEX WW_COMMAND_IMAGE=/bin/welcome.wasm \
  ww boot --listen /ip4/127.0.0.1/tcp/32125 \
  --with-http-admin 127.0.0.1:32126 --http-listen 127.0.0.1:32180
```

Wait for **this boot** to report `[kernel][INFO] ready`. On a trusted local
machine, read the Peer ID from the admin listener you just started. If the
port was already in use, stop here and choose free ports. For a remote
Host, obtain the Peer ID from the operator over a trusted channel.

In terminal 2, save the Host pin and recipient key path once. These commands
replace any existing command defaults. Use a CLI that supports command defaults.

```sh
export PATH="$HOME/.ww/bin:$PATH"
peer=$(curl -fsS http://127.0.0.1:32126/host/id)
umask 077
printf '%s\n' "/ip4/127.0.0.1/tcp/32125/p2p/$peer" > "$HOME/.ww/command-host"
printf '%s\n' "$HOME/.ww/command-recipient" > "$HOME/.ww/command-identity"
```

In any directory, run the command. If you previously exported
`WW_COMMAND_HOST` or `WW_COMMAND_IDENTITY`, unset them to use the saved defaults.

```sh
ww run welcome
echo $?
```

Expect the banner above, the same Peer ID and exit status `0`. The updated
CLI and welcome Cell use color automatically on a terminal. Run
`NO_COLOR=1 ww run welcome` to keep the alembic without styling. Redirecting
stdout to a file or pipe removes the markers and styling. The Cell still
accepts `--color` for compatibility. Check that
`curl -fsS http://127.0.0.1:32180/status` still reports `"status":"ok"`.
Use Ctrl-C in terminal 1 to stop the Host.

## Get the demo Cell

Use the following local file walkthrough for the installed Wetware v0.2.0
Host with Kubo 0.43.2 on ARM64 macOS. Stop the quickstart Host first.

From the root of the Wetware checkout containing this tutorial, build
`welcome.wasm` and copy it to a new directory. You need Make, Rustup,
Cap’n Proto 1.5.0 (`capnp`), [WASI SDK 34.0](https://github.com/WebAssembly/wasi-sdk/releases/tag/wasi-sdk-34)
and [wasm-tools 1.258.0](https://github.com/bytecodealliance/wasm-tools/releases/tag/v1.258.0).
Extract both ARM64 macOS archives under `$HOME` or adjust the paths below.

```sh
rustup toolchain install nightly-2026-08-30 --profile minimal --component rust-src
export WASI_SDK_PATH="$HOME/wasi-sdk-34.0-arm64-macos"
export WASM_TOOLS="$HOME/wasm-tools-1.258.0-aarch64-macos/wasm-tools"
make p3-welcome
demo=$(mktemp -d)
cp examples/welcome/bin/welcome.wasm "$demo/"
cd "$demo"
pwd
shasum -a 256 welcome.wasm
```

The build uses [locked dependencies](../../examples/welcome/Cargo.lock),
checks the component imports and strips custom sections. The checksum can
vary between checkouts. The tested build produced 666455 bytes with SHA-256
`e578b678080714d8a8d84e1b75c894c8edccb2a73448179b6e3915b8b923025a`.

Use this Bash shell as terminal 2. Open two more Bash shells, terminals 1
and 3, in the directory printed by `pwd`. Use the same file for the Host
mount and all three launches.

## Start a separate offline Kubo daemon

In terminal 1, create a disposable Kubo repository. The daemon serves the
Host and client over loopback with swarm networking disabled. You can leave
the quickstart Kubo daemon running on its default ports.

```sh
export IPFS_PATH="$PWD/kubo"
ipfs init --empty-repo
ipfs config Addresses.API /ip4/127.0.0.1/tcp/15071
ipfs config Addresses.Gateway /ip4/127.0.0.1/tcp/18071
ipfs daemon --offline
```

Wait for `Daemon is ready`. Leave the daemon running.

## Grant access to the demo Cell

In terminal 2, copy the installed filesystem into a fresh demo home.
Create separate keys for the Host and the command recipient. Keep both
private keys outside the mounted image.

```sh
export PATH="$HOME/.ww/bin:$PATH"
mkdir -p home/.ww
cp -R "$HOME/.ww/fhs" home/.ww/
export HOME="$PWD/home" IPFS_API=http://127.0.0.1:15071
ww keygen --output "$HOME/.ww/identity" >fixture-host.info 2>&1
ww keygen --output "$HOME/.ww/command-recipient" >fixture-recipient.info 2>&1
```

In the same terminal, mount the executable and grant the recipient permission
to run the bytes at `/bin/welcome.wasm` for this boot.

```sh
export WW_COMMAND_RECIPIENT=$(awk '/^Verifying key:/ {print $3}' fixture-recipient.info)
export WW_COMMAND_IMAGE=/bin/welcome.wasm
ww boot ./welcome.wasm:/bin/welcome.wasm \
  --listen /ip4/127.0.0.1/tcp/12025 --with-http-admin 127.0.0.1:12026 \
  --http-listen 127.0.0.1:12080
```

Wait for `[kernel][INFO] ready`. Leave the Host running.

## Run the local file

In terminal 3, pin the Host PeerID from terminal 2 and select the recipient key.

```sh
export PATH="$HOME/.ww/bin:$PATH"
export HOME="$PWD/home" IPFS_API=http://127.0.0.1:15071 IPFS_PATH="$PWD/kubo"
peer=$(awk '/^Peer ID:/ {print $3}' fixture-host.info)
export WW_COMMAND_HOST="/ip4/127.0.0.1/tcp/12025/p2p/$peer"
export WW_COMMAND_IDENTITY="$HOME/.ww/command-recipient"
ww run ./welcome.wasm --color
echo $?
```

Expect the welcome message above and exit status `0`.

Check that the Host still answers.

```sh
curl -fsS http://127.0.0.1:12080/status
```

Check that `status` is `ok` and that `peer_id` matches both `$peer` and the
Host Peer ID printed by the Cell.

## Optional — Run by CID and IPNS name

In terminal 3, add the same bytes to the offline repository and point its
`self` IPNS name at the file CID. Keep the daemon offline. The IPNS record
stays local and expires. Other readers cannot fetch the Cell from this demo.

```sh
cid=$(ipfs add -Q --cid-version=1 welcome.wasm)
name=$(ipfs key list -l | awk '$2=="self"{print $1}')
ipfs name publish --allow-offline "/ipfs/$cid"
ww run "/ipfs/$cid" --color
echo $?
ww run "/ipns/$name" --color
echo $?
```

Both runs use the original grant. Expect the same welcome message, Host
Peer ID and exit status `0` each time.

## Stop the demo

Press Ctrl-C in terminal 2, then in terminal 1. Close the demo shells to
discard their environment settings.
