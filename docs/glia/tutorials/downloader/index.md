# Finish the downloader

*Glia parses your edits. A local teaching evaluator runs them with simulated services. It doesn’t check types or effects statically.*

## 21. Ask more than one peer

So far we've waited for each answer before asking the next question. There's no need for the middle block to wait while we fetch the beginning.

The notebook offers two operations for this experiment. `Lab::start` reserves a slot for a block and returns a ticket. `Lab::finish` collects the reply and frees the slot. The lab routes 16 to Jo and the others to Mina. There are two slots. You control the order of collection. No real network or clock is involved.

```glia example=40 mode=f scenario=normal input=
let start id = perform Lab::start id
let finish ticket = perform Lab::finish ticket

let a = start 8
let b = start 16
let middle = finish b
let c = start 32
let last = finish c
let first = finish a
let recording = (first, (middle, last))
```

*Expected value (Some 8, (Some 16, Some 32))*

Three orders are hiding here. We issued requests for A, B and C. We collected B, C and A. We still want playback in the order A, B, A, C.

**Try it.** Move `let c = start 32` above `let middle = finish b`. Watch where you run out of room. Then put it back and try finishing the same ticket twice.

A real Cell may handle another request while a previous call is suspended. If you have to protect a slot, reserve it before you suspend. On resumption, check that the reply still belongs to the request you think it does.

## 22. Replay a bad afternoon

Here's a pure decision about a single block. It takes the currently accepted value and one new arrival. Once we have a verified value, a duplicate or a bad reply shouldn't erase it.

```glia example=41 mode=f scenario=normal input=
let missing = Byte::of_i32 (-1)
let keep b = Byte::of_i32 (Byte::to_i32 b)

let accept expected current arrival !pure =
  let candidate = Option::fold missing (Lab::check expected) arrival in
  Option::fold candidate keep current

let step = accept 16
let afterBad = step missing (Byte::of_i32 17)
let afterGood = step afterBad (Byte::of_i32 16)
let afterLate = step afterGood (Byte::of_i32 17)
let trace = (afterBad, (afterGood, afterLate))
```

*Expected value (None, (Some 16, Some 16))*

This time it's fine that both arguments to the last fold have already been evaluated. Computing `candidate` has no external effects. It could cost time, but it doesn't send a message.

**Replay it.** Swap the first two arrivals. Then replace the last arrival with `missing`. The final accepted block should be the same. Change every arrival to 17. Now no verified value should ever appear.

One assumption matters. The starting value must be either missing or already verified for this identifier. Pass `Byte::of_i32 99` as the initial value to see why. A function can be pure and still trust a bad premise.

## 23. Find another copy

A provider listing is a lead. It might point to an empty store. We still need permission to read and a way to verify each reply.

Let's put the repair from chapter 20 to work. Use the same rule for every provider. Stop at the first valid block. This fixed set of providers stands in for a discovery service.

```glia example=42 mode=f scenario=corrupt input=
let missing = Byte::of_i32 (-1)
let fetch read id =
  Option::fold missing (Lab::check id) (read id)

let orElse first backup =
  let keep b = func () -> Byte::of_i32 (Byte::to_i32 b) in
  let chosen = Option::fold backup keep first in
  chosen ()

let mina id = perform Lab::mina id
let jo id = perform Lab::jo id
let lee id = perform Lab::backup id

let find id =
  orElse (fetch mina id) (func () ->
    orElse (fetch jo id) (func () -> fetch lee id))

let result = find 16
```

*Expected value Some 16 · Corrupt reply*

Start with “Corrupt reply.” Mina doesn't have B. Jo sends the wrong byte. Lee sends a good copy. Switch to normal replies. How many calls disappear? Now change the final 16 to 8. Which provider sees the question?

**One more case.** Choose “No copy of B” and restore 16. You get `None`. Choose “No Jo grant.” The attempt stops with a permission error. Our program doesn't silently turn an authorization refusal into a cache miss.

For an actual network, you would ask for candidate providers by content identifier, select among permitted references and account for stale locations. Read [Content addressing and routing](https://docs.wetware.run/docs/explanation/content-addressing-and-routing/) for the Wetware side.

There's still a trust decision no provider lookup can make for you. If someone replaces both the blocks and the manifest, they can agree perfectly. How did you get the original manifest from your friend?

## 24. Pick up where you left off

The application stopped halfway through. We already have verified A and C. It would be a shame to ask for them again.

The notebook's “Restart” scenario starts with those two bytes in a small store. `Lab::local` looks up a block. `Lab::save` stores a byte under its own numeric value. Each run starts with a fresh store, so you can repeat the experiment.

```glia example=43 mode=f scenario=restart input=
let local id = perform Lab::local id
let inventory = (local 8, (local 16, local 32))
```

*Expected value (Some 8, (None, Some 32)) · Restart*

Here is the whole downloader in one place. Read it backwards from `main` if you like. First we obtain three distinct blocks. Then we open the three optional values. Only after all three succeed do we write the recording.

```glia example=44 mode=f scenario=restart input=
let missing = Byte::of_i32 (-1)
let keep b = Byte::of_i32 (Byte::to_i32 b)

let verify id reply !pure =
  Option::fold missing (Lab::check id) reply

let orElse first backup =
  let use b = func () -> keep b in
  let chosen = Option::fold backup use first in
  chosen ()

let find id =
  let a = verify id (perform Lab::mina id) in
  orElse a (func () ->
    let b = verify id (perform Lab::jo id) in
    orElse b (func () ->
      verify id (perform Lab::backup id)))

let store b =
  let _ = perform Lab::save b in
  keep b

let obtain id =
  let cached = verify id (perform Lab::local id) in
  orElse cached (func () ->
    Option::fold missing store (find id))

let emit b = perform IO::write_byte b
let play a b c =
  let _ = emit a in
  let _ = emit b in
  let _ = emit a in
  emit c

let ready block next = Option::fold () next block

let main () =
  let a = obtain 8 in
  let b = obtain 16 in
  let c = obtain 32 in
  ready a (func x ->
    ready b (func y ->
      ready c (func z -> play x y z)))
```

*Expected value () · Output 08 10 08 20 · Restart*

## The final test

**Run the acceptance tests.** Keep an eye on both the event log and the output.

- **Restart.** A and C come from the local store. Only B needs remote requests. You should hear the first note twice, in positions one and three.
- **Normal.** All three unique blocks need fetching. Look for three saves and four output bytes.
- **Corrupt reply.** Jo sends 17 instead of 16. Lee rescues the download. You should hear exactly the same tune.
- **Jo times out.** Trace the fallback. Check that the output is still `08 10 08 20`.
- **No copy of B.** The log shows useful work, but the output must remain empty. A partial recording should never pass for a complete one.

**Your final edit.** Instead of playing the first note twice, play the middle note twice. The new output should be `08 10 10 20`. How many additional network requests did that cost?

This is a fixed-size, sequential downloader running against book fixtures. We traded the parallel requests from chapter 21 for a smaller program whose policy is easy to inspect. The restart scenario preloads a known snapshot. It doesn't write to your disk. A native version needs real service bindings, bounded concurrent transfers, durable state, explicit failure reporting and a trusted manifest of content identifiers.

The most useful pieces to keep are the boundaries. `verify` can work offline. `find` chooses whom to ask. `obtain` decides when a local copy is good enough. `play` knows the recording order and nothing about the network.

Take one last look at the first line of `main`. Someone reading it doesn't have to know how many peers answered, how often a block was requested or whether the application just restarted. They can see what the program needs next.

## Notes on this edition

The interactive reader embeds the [Glia frontend](https://github.com/wetware/ww/tree/a7d42cbb9fe1a5f98311bb54f933ce5099635ad6/glia/frontend) compiled to WebAssembly. The explanations follow the [language specification](https://github.com/wetware/ww/blob/a7d42cbb9fe1a5f98311bb54f933ce5099635ad6/doc/glia/README.md) and [first-command grammar](https://github.com/wetware/ww/blob/a7d42cbb9fe1a5f98311bb54f933ce5099635ad6/doc/glia/frontend-contract.md). A successful parse establishes syntax only.

The local evaluator supports the examples in this book, including closures and calls that a limited backend may not lower. It has no static type or effect inference. The runtime guard for `!pure` only catches operations reached during evaluation. No code is sent to a server. The examples share neither state nor authority. The compiler, authenticated toolchain and native service language have their own [implementation roadmap](https://github.com/wetware/ww/issues/864).

### Lab equipment

- `Lab::positive` turns a positive integer into an optional flag. `Lab::check` compares an integer identifier with a one-byte block. Both are pure teaching functions.
- `Lab::worker` and `Lab::wait` simulate launch and observation. `Lab::start` and `Lab::finish` model a two-slot request queue. Use each ticket only in its own exercise.
- `Lab::mina`, `Lab::jo` and `Lab::backup` read from simulated providers. `Lab::local` and `Lab::save` operate on a per-run cache.
- These names aren't proposed standard-library APIs. The simulated calls, ordered events and synthesized notes are there so you can change the program and see what follows.

[Back to Learn Glia](/docs/tutorials/) · [Explore effects and capabilities](/docs/explanation/)
