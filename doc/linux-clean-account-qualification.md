# Linux clean-account qualification

`scripts/qualify_linux_accounts.py` automates disposable clean-account Linux
qualification for first run and native service lifecycle. It builds signed
schema-2 fixture packages with ephemeral test keys, creates or accepts a
disposable OrbStack Linux systemd machine, runs the checks as root with isolated
`wwr3-*` accounts under `/home`, and removes those accounts and fixtures on
exit. It does not read or modify the operator's `~/.ww`, register host services,
or use production credentials, signing or publication.

## Run

Host mode runs on macOS with OrbStack and `/mnt/mac` file sharing. It needs a
GNU ARM64 Linux `ww` ELF, the built FHS directory, a private-capable fixture
package tool, the host `ipfs` CLI for the disposable IPNS record, and a GNU
ARM64 Linux Kubo CLI for the guest Host boot snapshot.

```sh
python3 scripts/qualify_linux_accounts.py \
  --binary target/linux-build/release/ww \
  --fhs target/fhs \
  --package-tool /path/to/disposable/ww-release-package \
  --ipfs "$(command -v ipfs)" \
  --linux-ipfs /path/to/linux/ipfs \
  --output .context/tmp/linux-clean-accounts
```

Omit `--machine` to create and delete a disposable Debian trixie ARM64 OrbStack
machine automatically. Supply `--machine NAME` to use an existing disposable
machine without deleting it. `--keep-machine` retains an automatically created
machine after a failed run. The same script supports `--inside-vm --fixture DIR
--output REPORT` for execution inside a disposable root Linux systemd guest.

## Checks

- Real PTY interaction with the Python-free preview bootstrap piped through
  `/bin/bash`, completed-line default-Yes PATH consent, existing or absent
  `.bashrc` preservation, and a new interactive terminal resolving bare `ww`
  with exit status 0.
- Fresh private identity, authenticated FHS owner policy and welcome image,
  legacy-file absence, no automatic service registration or namespace config.
- Installed systemd user service registration, enablement, readiness, owner
  authentication and `ww run welcome`.
- Authenticated native replacement of a running service from fixture release A
  to B, followed by retained rollback to A. Identity, owner policy, FHS, private
  state, unit bytes, enablement, readiness and welcome execution remain
  unchanged.
- Two simultaneous service accounts with separate private
  `$HOME/.ww/.ww-wasmtime-v1` caches. Each `.ww` and cache directory is mode
  `0700`; the second account cannot read the first cache, including a recreated
  world-readable cache entry, while the first Host remains ready.

## Output and limits

The host writes `report.json` with environment, checks, fixture roots, digests,
readiness and cleanup results. All fixture private keys are removed before the
guest runs. The automation covers GNU ARM64 Linux/systemd, matching managed
native replacement; it does not replace x86-64 installer or physical-machine
acceptance. The private fixture package tool is not in the public tree; its
availability and final production pinning remain release-qualification inputs.
