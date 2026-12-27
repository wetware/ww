# Locality and purity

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

[Keep a validator pure](/docs/how-to/pure/) shows where to put the boundary.
