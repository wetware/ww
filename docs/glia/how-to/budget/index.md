# Keep a download within budget

**Library sketch.** A peer offers blocks in order. You have a 24 MiB transfer budget. Take the longest prefix that fits, without skipping ahead to smaller blocks.

```
let plan budget sizes =
  let take state size =
    let (left, n) = state in
    if size > left then Stop state
    else Continue (left - size, n + 1)
  in
  sizes | List::fold_until take (budget, 0)
```

```
plan 24 [8, 16, 32, 4]
```

Expect `(0, 2)`. You can take the first two blocks. The third would exceed the budget.

Try `plan 23 [8, 16, 4]`. Expect `(15, 1)`. The final block would fit on its own, but the second block ends the prefix.

Use nonnegative sizes and a budget expressed in the same units. Keep the budget, each size and the number of blocks within the signed 32-bit range. This plans a transfer from advertised sizes. Enforce the limit again as bytes arrive.
