# Decentralized software distribution

**Exploratory design note · December 2026**

This note records possibilities and trade-offs. It creates no roadmap commitments,
implementation requirements or research assignments. All commands, addresses and
layouts below are illustrative. The [Glia design record](../glia/language-design.md#r3-library)
defines the narrower R3 scope.

## What should someone be able to do after installing Wetware?

Imagine finding a distributed key-value store in a catalog. You can see who
published it, what it does, which Hosts can run it and what access it needs.
You try it without installing the author's compiler or opening an account with
a hosting service. A colleague can run the exact release you tried, even after
the author publishes an update.

Later you want to use its client library. Eventually you find a bug and want
to contribute a fix. Those three visits to the same project have different
requirements.

| Intent | Possible interaction | What the user needs |
| --- | --- | --- |
| Try the service | `ww run alice.dev/kv` | A compatible executable and a clear authorization decision |
| Build a client | `ww glia add alice.dev/kv-client` | A library, its interface and reproducible dependencies |
| Contribute a fix | `git clone ww://alice.dev/kv` | Source, history, branches and a way to contribute upstream |

A single project page could link all three. Each artifact could have its own
identity, version and publication path. A library might be Glia source or a
compiled Wasm component. Whether these need a common format is open.

The ambition is to make decentralized publication as approachable as ordinary
Git and package tools. A useful test is whether two developers with Git and
Wetware can share a project without owning a domain or registering with a
service. How much complexity would that impose on everyone else?

## What would a catalog provide?

Consider `pkg.wetware.run` as a place to browse ready-to-run applications,
read documentation and inspect releases. It could list independent publishers,
host official projects, or retain copies of selected releases. Each role brings
different obligations.

- **Discovery.** If the catalog disappears, can someone with a project address
  still obtain the software? Can another catalog index the same project?
- **Availability.** Alice publishes from a laptop and closes the lid. Who
  keeps the release available to Bob tomorrow? Who pays for storage, and when
  can a mirror discard it? A content identifier alone cannot keep bytes online.
- **Trust.** Can Bob tell an entry listed by a catalog from one endorsed by
  its operator? How does he verify the publisher and the selected bytes?
  Permission to run the application remains a separate decision.
- **Deployment.** A search application might have a crawler, indexer and query
  service. Is the published unit one command, several independently usable
  components, or a description of a deployment? What would a user authorize
  before anything runs on another Host?

A catalog could be useful even if publication remains entirely independent.
The official Wetware release channel has its own [authentication and recovery
requirements](../release-publication.md). A convenient DNS alias for finding
releases would still leave those trust decisions in place.

## What does a name promise?

Three questions arise when Bob types `alice.dev/kv`. Who can publish updates?
Which project does he mean? Which exact bytes did he receive? They come apart
when a domain changes hands, a project moves or a maintainer rotates a key.

One candidate is to use publisher-controlled discovery for the first lookup.
For a source dependency, try DNSLink at the host and resolve the remaining
path inside the published tree. On a definitive absence of a DNSLink record,
try Git over HTTPS. This would give `github.com/alice/kv` and
`git.example.org/alice/kv` the same rules without maintaining a list of forges.

A timeout, malformed record, inaccessible target or missing path would stop
resolution. In particular, a domain might publish a website through DNSLink
and serve unrelated Git repositories. An explicit Git address would remain
useful. An apparent negative DNS response also raises a first-use trust
question. A fallback policy needs an answer for that before adoption.

| Candidate spelling | Intended meaning |
| --- | --- |
| `/git/github.com/alice/kv` | Explicit Git acquisition using a proposed Wetware shorthand |
| `/ipns/alice.dev/kv` | Explicit mutable name and path |
| `/ipfs/<cid>/kv` | Exact content root and path |
| `../kv` | Local development source |

Another option is to give bare names one meaning and always require an
explicit prefix for the other. That saves a lookup and makes failures easier
to explain. Would users prefer that to the convenience of automatic discovery?

A project tool could record the selected mechanism, publisher evidence and
immutable result on first acquisition. Ordinary builds would reuse that
selection. An update could advance a version while preserving the original
source. A change of publisher or mechanism deserves a separate visible choice.
An executable lookup may need different rules. Finding a Git repository does
not tell a launcher which binary the author intended to release.

## How much Git does distribution need?

Alice could continue pushing to her existing forge and publish releases from
CI. A more ambitious possibility is an authoritative decentralized Git remote.
Git's [remote helper interface](https://git-scm.com/docs/gitremote-helpers)
could let an installed helper handle ordinary `git fetch` and `git push`.

| Representation | What it buys | What remains to solve |
| --- | --- | --- |
| Export selected source files into UnixFS | Direct file access and small releases | Define reproducible export rules and bind the result to the original revision |
| [Serve a bare Git repository through UnixFS](https://docs.ipfs.tech/how-to/host-git-repo/) | Stock Git can clone a prepared mirror through an HTTP gateway | Publishing writes, pack layout, retention and which refs to expose |
| [Represent native Git objects in IPLD](https://github.com/ipfs/go-ipld-git) | Follow commits, trees and blobs directly without exporting a checkout | Codec support, integrity policy, mutable refs and Git interoperability |

For example, a publisher could make new objects available, then advance a
signed IPNS name to a directory of branch and tag references. A reader could
resolve that name once and fetch from the resulting immutable root. A tag
name can move even when the object it identified remains immutable.

What does a successful push guarantee if replication fails? How do two
maintainers avoid losing concurrent updates? How do they delegate publication
and recover from key loss? A read-only release mirror avoids much of this
coordination. Selecting a release by tag alone does not require full Git hosting.

Relevant experiments include [Git IPFS Remote Bridge](https://github.com/ElettraSciComp/Git-IPFS-Remote-Bridge)
and the archived [git-remote-ipld](https://github.com/ipfs-shipyard/git-remote-ipld).
Neither implementation is a dependency of this design note.

## Where might Wetware and Glia meet?

Wetware could provide verified acquisition, retention and transfer for many
kinds of content. Glia understands module names, interfaces, compiler profiles
and dependency conflicts. A simple test of this division is whether a Rust
author can publish the same kind of runnable application as a Glia author,
and whether users of either application can ignore its build dependencies.

For larger Glia projects, a manifest could express the author's intent while
a lockfile records exact transitive selections. A developer could share a
human-readable name without requiring collaborators to discover CIDs by hand.
Could published libraries bind their own dependencies precisely enough to
make the project lockfile smaller? When would version solving become necessary?

Other possibilities include explicit immutable imports or an FHS layer that
supplies additional sources under a path such as `/src`. These raise questions
about shadowing, offline builds, authority to fetch missing data, and whether
two machines see the same inputs. Mutable imports add the question of when a
name may change. None of these extensions is required for the bundled library.

## Comparisons worth keeping

- [Go modules](https://go.dev/ref/mod) separate repository naming from proxy
  distribution. [Cargo](https://doc.rust-lang.org/cargo/guide/cargo-toml-vs-cargo-lock.html)
  separates dependency intent from a recorded resolution.
- [npm](https://docs.npmjs.com/about-npm/) and [Docker Hub](https://hub.docker.com/)
  suggest different starting points for discovering a library and trying an
  executable.
- [Unison](https://www.unison-lang.org/) and [Radicle](https://radicle.xyz/)
  raise different questions about the unit of identity, from a definition to
  a collaborative project.

The question tying these ideas together is what the user must understand
when things go wrong. Can Bob tell whether a name changed, a release lost
its last replica, a binary is incompatible or a Host declined to run it?
An ordinary successful command should be short. Its failure should explain
which decision the user can actually make.
