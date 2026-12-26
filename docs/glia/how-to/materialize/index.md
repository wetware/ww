# Work with a shared map offline

You’re about to lose your connection. You want to check the track list on the train. You might also want to listen to it. Prepare those two jobs separately.

## Bring the index into memory

Choose the recording version and use its reader to materialize the sound map. Materialization reads the collection into a resident value. If that step fails, keep the failure visible. An empty map would tell the editor that every name is missing.

**Library sketch.** Start with the part that checks names. It only needs a resident map and a playback order.

```
let unknown sounds order !pure =
  let missing name =
    match Map::get name sounds {
      case Some _ -> false
      case None -> true
    }
  in
  order | List::filter missing
```

Try it with local stand-ins for the audio links.

```
let order = ["A", "B", "A", "C"]
let sounds = {"A": "rain", "C": "wind"}
unknown sounds order
```

Expect `["B"]`. Now add the bell.

```
let complete = sounds | Map::insert "B" "bell"
unknown complete order
```

Expect `[]`. You can repeat either check without contacting a store.

## Put the read outside the check

Pass in a function called `load` that materializes the chosen snapshot using your reader.

```
let inspect load order =
  let sounds = load () in
  unknown sounds order
```

Use `attempt (inspect load order)` where you can recover from a failed load. A successful check with no unknown names gives `Ok []`. If loading fails, the check never runs.

## Take the audio with you

The resident map contains links. For offline playback, fetch and verify the audio each distinct link identifies and keep it locally along with the order and index. For a player that must survive a restart, save those inputs somewhere that outlives the session.

Disconnect the upstream reader and play A, B, A, C. Remove B from a disposable local copy and repeat the check. The names should still resolve in the map. Playback should report the missing audio at the second position.

[Why can a valid link go silent?](/docs/explanation/retention/)
