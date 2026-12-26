# Try a different peer

**Library sketch.** You want to compare two download plans without contacting either peer. Keep the block IDs fixed and change only the preferred source for B.

```
let original = {"A": "Mina", "B": "Jo"}
let nearby = original | Map::insert "B" "Lee"
let offline = original | Map::remove "B"
```

Check each plan against the same key.

```
let source plan = Map::get "B" plan
```

```
(source original, (source nearby, source offline))
```

Expect `(Some "Jo", (Some "Lee", None))`. The last plan has no preferred source for B. You can still fall back to the original.

These strings name peers for the plan. To request bytes you’ll also need a reference to the selected store. See [who makes the next call](/docs/explanation/capabilities/#who-makes-the-next-call).
