# Find the first missing block

**Library sketch.** You want to resume playback as soon as possible. Ask for the first missing piece in playback order. Stop searching as soon as you find one.

```
let first_missing cache blocks =
  let check _ id =
    match Map::get id cache {
      case Some _ -> Continue None
      case None -> Stop (Some id)
    }
  in
  blocks | List::fold_until check None
```

Try an inventory with a zero-length block. Presence is what matters.

```
let blocks = ["A", "B", "A", "C"]
let cache = {"A": 0, "C": 32}
```

```
first_missing cache blocks
```

Expect `Some "B"`. The search visits A and B. It skips the second A and C.

After the download, add B to a new inventory and check both versions.

```
let updated = cache | Map::insert "B" 16
```

```
(first_missing updated blocks, first_missing cache blocks)
```

Expect `(None, Some "B")`. An empty playback list also gives `None`.

This search never contacts a peer. If you need a count of **all** missing positions, use [List::filter](/docs/reference/api/#listfilter) followed by [List::length](/docs/reference/api/#listlength). For the first missing block, [List::fold_until](/docs/reference/api/#listfold_until) lets you stop early.
