# Install Wetware v0.2.0 and boot your first Host

Install an authenticated Wetware release, start a Host in the foreground, and
request a response from its bundled status Cell. Use a shell on the machine
where you want the Host to run.

## Start Kubo

Have [Kubo](https://docs.ipfs.tech/install/command-line/) 0.40.0 or newer,
Python 3, OpenSSL 3.x or 4.x, and curl on your path. The walkthrough uses Kubo
0.43.1 on GNU/Linux and 0.43.2 on ARM64 macOS. On macOS, run `openssl version`
to check which implementation your shell uses.
See [installation and recovery](../installation.md) for platform and trust
requirements.

If this is your first use of Kubo, initialize an empty repository.

```sh
ipfs init --empty-repo
```

Start the daemon and leave it running while you install and boot Wetware.
If you already run Kubo, use that daemon.

```sh
ipfs daemon
```

Wait for `Daemon is ready`. In another terminal, confirm your CLI can talk to
the daemon.

```sh
ipfs swarm peers
```

The command can succeed before peers have connected. Kubo needs network
connectivity to discover and retrieve the release.

## Install the release

Download the installer and run it only after the download succeeds.

```sh
(
  set -e
  installer=$(mktemp)
  trap 'rm -f "$installer"' EXIT
  curl -fsSL https://wetware.run/install.sh -o "$installer"
  sh "$installer"
)
```

The installer discovers the published release and authenticates the package.
After `Wetware installed successfully!`, the installer prints a `Release` line.
For v0.2.0, the line contains
`bafybeid4hrm4ydmvwbqcolng7eyztrlhmyen4bey47gzizkcmxonobdz5a`.
The installer can offer to add `~/.ww/bin` to your shell’s path. The commands
below use the full binary path.

```sh
"$HOME/.ww/bin/ww" --version
```

The v0.2.0 release prints `ww 0.2.0`. The no-argument installer follows the
published release selection, which can move as new releases ship. If the
reported version differs from the release you intend to use, see
[explicit release selection](../installation.md) before continuing.

## Boot and call the status Cell

Keep the Host running in the terminal where you boot it.

```sh
"$HOME/.ww/bin/ww" boot --http-listen 127.0.0.1:2080
```

If the swarm port 2025 or HTTP admin port 2026 is occupied, use loopback
listeners with ports assigned by the operating system. The ARM64 macOS test
used these settings through `WW_LISTEN` and `WW_HTTP_ADMIN`. The equivalent
flags are:

```sh
"$HOME/.ww/bin/ww" boot --http-listen 127.0.0.1:2080 \
  --listen /ip4/127.0.0.1/tcp/0 \
  --with-http-admin 127.0.0.1:0
```

Wait for `[kernel][INFO] ready`. From another terminal on the same machine,
request `/status`.

```sh
curl -fsS http://127.0.0.1:2080/status
```

Expect HTTP 200 and a JSON object with `"status": "ok"` and a non-empty
`peer_id`. The peer ID identifies your Host. The response also lists the Host’s listen
addresses and peer count. The `/status` response reports `"version": "0.1.0"`
for the bundled status Cell. The Host version is `ww 0.2.0`.

To interrupt the foreground Host, press Ctrl-C in its terminal. See
[#985](https://github.com/wetware/ww/issues/985) for the ongoing work on
orderly Ctrl-C shutdown.

## If you get stuck

| What you see | What to check |
| --- | --- |
| The installer cannot fetch `ww-release` | Check `ipfs swarm peers` and whether Kubo can reach the IPFS network. |
| The installer rejects your home directory | Use a home directory that you own. The directory cannot be a symlink or writable by other users. |
| The shell cannot find `ww` | Check `"$HOME/.ww/bin/ww" --version`. The installer can offer to add that directory to your path for future shells. |
| Boot reports an address already in use | Check the address in the Host diagnostic. Use the loopback workaround above if port 2025 or 2026 is occupied. If port 2080 is occupied, choose a free loopback port and use it in both the boot command and the curl URL. |
| Curl cannot connect to `/status` | Check that the Host is still running, that it finished startup, and that your curl port matches `--http-listen`. |

## Next step

[Run the welcome Cell](run-command.md) and compare the Host Peer ID it
prints with the Peer ID from the demo Host’s `/status` response.
