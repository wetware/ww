# Keep a validator pure

Suppose a block validator must check transactions against a local snapshot. You want the compiler to catch a future change that adds a network request or writes a log.

## Declare the boundary

Place `!pure` between the final parameter and the equals sign. In this illustrative excerpt, your application supplies `check`.

```
let validate snapshot block !pure =
  check snapshot block
```

The check includes effects that reach the validator through functions it calls. Giving a remote lookup a warm cache does not remove its potential network effect.

## Move the operation

1. Obtain the missing blocks before calling `validate`. Handle unavailable data separately from an invalid transaction.
2. Pass the validator a snapshot it can read entirely from memory.
3. Return a decision. Let the caller handle logging, publishing and storage.

## Verify the change

Open the [validation exercise](/#local). Choose **Fetch a block** and then **Write a log**. Both violate the promise. Choose **Local state** to see a check that stays within the boundary.

A pure calculation can still be wrong or fail to finish. Test the protocol’s decisions against expected outcomes as well.
