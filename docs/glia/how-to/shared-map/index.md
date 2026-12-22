# Read a shared map

You have the playback order A, B, A, C. Before playing the bell, look up B in the shared sound map. The answer is a link to the audio. Reading the audio is a separate step.

## Ask for one key

**Library sketch.** Here `lookup` is the lookup function your application supplies for this version of the map. It uses a reader you’ve authorized. The example lets you try the recovery logic without choosing a storage API.

```
let describe reply =
  match reply {
    case Ok (Some _) -> "ready to fetch"
    case Ok None -> "unknown sound"
    case Error _ -> "lookup failed"
  }

let check lookup key =
  describe (attempt (lookup key))
```

Try the two successful outcomes in the shell.

```
describe (Ok (Some "bell"))
describe (Ok None)
```

Expect `"ready to fetch"` and `"unknown sound"`. The string stands in for the link. Keep the actual link and error in your player so it can act on them.

## Check the failure path

1. Ask for B with the map available. Follow the returned link to read the sound.
2. Ask for a name missing from this version, such as Z. There’s no audio to fetch. Retrying the same complete lookup against the same version won’t add that key.
3. Use a fresh reader with a required map block unavailable. If resolution fails, leave the entry undecided. Try another authorized source for the same version or report the failure.

Run one more check with the map available and the **audio** missing. The lookup for B still succeeds. That’s how you can tell the difference between a broken index lookup and a sound you can’t play.

If you need to check every name before disconnecting, [materialize the map](/docs/how-to/materialize/). See [typed failures](/docs/reference/types/#typed-failures) and [shared collections](/docs/reference/api/#shared-collections).
