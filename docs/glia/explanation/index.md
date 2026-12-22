# How Glia works

Your downloader asks for a piece of a recording. Does the request leave your machine? Which peer can it reach? And if it times out, what do you actually know?

Glia gives those questions different answers. The first depends on what the operation can do, the second on the reference you supplied, and the third on the outcome of this particular call.

## What can a call do?

A function’s result type tells you what kind of value it returns. Its inferred effects describe what may happen along the way. A lookup that can contact a peer has a different effect from a lookup that reads only a resident value.

That distinction survives an extra layer of code. If a helper calls a lookup supplied as an argument, the effects of that call contribute to the helper’s effects. Passing a function around does not by itself run it.

## How does Glia know the type?

```glia example=301 mode=f scenario=normal input=
let twice f x = f (f x)
let double n = n * 2
let result = twice double 3
```

*Expected value 12*

Look at the inner call first. Whatever `f` returns becomes the argument to the outer call. So the output of `f` has to fit back into its input. Glia can learn that much without knowing what `f` does.

Multiplication gives it the next clue. In this example `double` takes an integer and returns an integer, so `twice double` does too. The first call produces 6 and the second doubles that to 12.

Try replacing `double` in the last line with `(func x -> x + 1)`. The result changes to 5. The relationship between the types stays the same.

This is why a tiny definition can be surprisingly reusable. The checker keeps the relationships the body requires and leaves room for the caller to choose the rest. The notebook demonstrates the calls. The [type checker](/docs/reference/types/#inference) makes the inference.

## Why does a callback change the effects?

Consider a counter that accepts a test. It runs that test on each item and counts the matches. You can hand it a comparison, or a comparison that prints every item it sees. Both tests return a Boolean. Only one writes a log.

Here’s the proposed collection signature from [the landing page](/#effects).

```
count : ('a -> bool !e) -> list<'a> -> i32 !e
```

Read the two occurrences of `!e` together. The first describes what the test can do. The second says those effects travel with the call that counts the items. You can pass the counter through another function without losing that information.

Suppose the list is empty. This particular run prints nothing. The function can still print when given a nonempty list. A trace tells you what happened on one run. The signature tells you what callers have to allow.

## How local is local?

Imagine unplugging the network cable. Your program can still write a log, read the clock or ask a service on the same machine for data. All three can make a result depend on something outside the calculation.

`!pure` is a stronger requirement than staying off the network. The computation can’t let an effect escape, even through a function supplied by its caller. A helper can still do substantial work with the values you passed it.

Where you draw the boundary matters. Consider these two steps.

```
let decide snapshot !pure = check snapshot
let answer = decide (fetch_snapshot ())
```

Here `check` and `fetch_snapshot` belong to the application. The caller fetches the snapshot before entering `decide`. The annotation constrains the decision. It makes no promise about the work needed to prepare its input.

That separation is useful in a distributed protocol. Two peers can disagree about which snapshot is current. Give them the same snapshot and you can test the decision independently of either peer’s connection.

## Can a warm cache hide a network call?

You’re reviewing a validator. It reads a block from a cache and checks a transaction. You run the test suite with networking disabled. Everything passes.

Now somebody adds a fallback. Whenever a block is missing, the cache asks a peer. Your tests still pass. Every block they need is already present.

The important change is the new path through the program. A cold cache can now turn validation into a network request. A slow peer can now delay the decision.

A `!pure` requirement on the validator makes the compiler check that boundary through the helpers it calls. If the lookup can send a request, the check fails even when the test cache is warm.

A useful division of work follows. Fetch a snapshot first. Validate the snapshot. Then let the caller decide what to publish. You can now repeat the decision with the same data after the peer has disappeared.

[Keep a validator pure](/docs/how-to/#keep-a-validator-pure) shows where to put the boundary.

## Which store can it use?

A capability is a reference that gives its holder permission to invoke the operations it exposes. An effect telling you a remote call is possible grants no access to either peer.

In this example A has the block and B doesn’t. A reader for B lets you learn that B has no copy. To ask A for the bytes, you need a reference to A. Neither reader lets you write. Try each case in the [capability exercise](/#grants).

## Who makes the next call?

A price tracker and an auction’s bid feed have never met. Your app can call both. When you give the tracker a reference to the feed, you’re making an introduction.

The next request goes from the tracker to the feed. Your app doesn’t have to poll the feed, forward the answer or stay in the middle of every later request. The tracker can use the operations exposed by the reference while it remains valid.

You still hold your copy. And the tracker has learned nothing about how to ask your wallet to sign a bid. That would take another introduction.

[Watch the introduction](/#authority). The new arrow is the important one. It shows a call the tracker can now make for itself.

## Is a missing block a failure?

Ask a store for B. There are several ways to come away empty-handed, and each calls for a different decision.

| What happened | What you know |
| --- | --- |
| The store replied that B was absent. | You can look elsewhere. You have an answer from this store. |
| The request timed out. | You have no answer. The store might have B. |
| You had no reference to the store. | You couldn’t send this request in the first place. |
| The store returned bytes that failed verification. | You received a reply. You can’t use those bytes as B. |

Suppose you record every timeout as “absent” in the local inventory. After a temporary outage the downloader will confidently skip the very peer that holds the last piece.

That’s why a lookup can return an optional value and still have a typed failure. The option describes the answer. The failure tells you why you couldn’t obtain one. [The scope of attempt](/docs/reference/types/#typed-failures) determines where your program gets to make that distinction.

## Where does a line end?

Imagine the word *café* arriving over a pipe. Its UTF-8 bytes might arrive in two chunks.

```
63 61 66 c3
a9 0a
```

The first chunk ends halfway through the last letter. The second begins with the rest of it and ends with a newline. Neither chunk is a complete line. Taken together they’re perfectly good text.

A byte reader can hand each chunk straight to a hex encoder. An incremental text decoder keeps the unfinished character until it has enough bytes to decide what it means. A line reader has a different job. It waits for the record boundary.

These distinctions matter even on one machine. Changing a producer’s buffer size mustn’t turn one match into two, lose a letter or make valid input appear malformed. A stream that ends halfway through a character really is malformed. A chunk that ends there is routine.

A slow consumer also changes the pace. When the writer can’t accept more bytes, bounded buffering lets the reader slow down. A program that collects every line in a list gives up that advantage. Even a streaming program that needs an entire record at once has to account for the largest record.

Compare [hex encoding](/docs/how-to/#print-bytes-as-hex) with [filtering a log](/docs/how-to/#filter-a-log).

## What stays in the shell?

```
let sample = next ()
let again () = next ()
```

Suppose `next` reads a byte. Defining `sample` consumes one immediately. Evaluating `sample` ten times gives you the same saved result. Defining `again` consumes nothing. Every call to `again ()` requests another byte.

The same distinction applies to a running worker. Bind the result of launching one and the session keeps the handle. Waiting on that handle a second time doesn’t launch another worker.

This is why recovering from a bad line can’t mean replaying the entire session. Replaying a definition might read another byte, start a second worker or send a request twice. The shell retains the bindings from successful submissions. See [failed checks](/docs/reference/shell/#failed-checks).

## Why pin the library?

At the prompt you build a function using a library’s idea of a word. Halfway through the session an update changes the text library. Should a function you defined ten minutes ago quietly acquire different behavior?

Glia resolves a session’s modules against one source inventory. A later phrase must keep using that selection or stop if it can no longer do so. The same rule keeps a single build from mixing files from two installations.

A component carries the library code it uses. You can run that component on a compatible machine without installing the source tree there. The receiving machine still decides whether to run it and what to grant it.

That gives you two distinct reasons to keep something. Keep the source and its toolchain identity to reproduce a build. Keep the component to run those particular bytes again.

## Can I borrow your compiler?

The same distinction applies to the [compiler-sharing demonstration](/#closing). You can grant a teammate permission to run the build pipeline. They supply source and receive a component. Running that component on the provider’s machine takes a separate grant.

In that scenario the provider sees the submitted source. The local browser exercises on this site never send your input to a remote compiler.

## Why keep the old version?

Imagine Jo goes offline while you’re deciding where to get B. You can draw up a second plan without Jo, compare it with the first and keep either one. There’s no need to undo a series of edits.

Persistent collections make this practical by sharing unchanged structure. A list with a new first item can reuse the previous list as its tail. Two versions of a map can share the parts untouched by an update. Keeping old versions alive also keeps the data they still refer to.

There’s a limit to what a snapshot tells you. Yesterday’s list of peers can tell you who advertised B yesterday. It can’t tell you who will answer today. And keeping a reference in a collection doesn’t freeze the service at the other end.

That’s why you can replay a plan against a local inventory and get the same answer, while sending the very same requests twice can give you two different outcomes.

[Compare three cache versions in Learn Glia.](/docs/tutorials/files/#keep-both-versions)

## What happens when you run a file?

Consider the [one-byte command](/docs/how-to/#run-a-command-in-a-pipe).

```sh
printf 'Hi' | ww run first.glia
```

The source comes from the local file. The two bytes from `printf` are waiting for your program. They never become input to the Glia parser.

1. The installed toolchain selects one compiler generation and its matching library snapshot.
2. The frontend reads the source, checks it and lowers the program to WebAssembly text for the command interface.
3. The builder supplies the component interface. The assembler encodes the component and checks that it is valid for the target.
4. The launcher requests permission to run those exact bytes. If granted, the program receives its own arguments and streams.

The command writes H. The compiler never needed access to the stream carrying Hi to decide what the program meant.

Explicit compilation stops after the build and saves the component. That makes it possible to review the resulting artifact, distribute it or run it repeatedly with different inputs. See [commands and compiler](/docs/reference/commands/).

## What does a name give you?

`IO::write_byte` names an operation. It doesn’t choose the file, terminal or pipe that receives the byte. The caller supplies the output stream when it starts the command.

A module import solves a different problem. It lets the compiler resolve a declaration. You can inspect the code of a downloader, import its pure planning functions and run those functions with no connection to a peer.

Even a peer’s name is only data. A reference to its service is what lets you make a call. Keeping these distinctions visible is one reason the same library code can be useful in a shell, a local test and a process running on somebody else’s machine.
