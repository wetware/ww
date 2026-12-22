# Follow the links

We know how many links the home page contains. Now visit every destination, including the ones we find along the way.

## 9. Put a website in a function

Open a fresh shell. This is the entire site.

```
let links path =
  if path == "/" then ["/about", "/docs", "/contact", "/about", "/docs"]
  else if path == "/about" then ["/docs", "/"]
  else if path == "/docs" then ["/contact"]
  else []
```

Try `links "/contact"`. An empty list is the right answer. In this little world every path we follow exists. When we switch to HTTP we’ll need a separate way to say a page could not be read.

Try `links "/about"`. The second link goes right back home. A crawler that follows every link forever is going to spend a lot of time on these two pages.

## 10. Remember discoveries

The *frontier* is the work you know about and haven’t finished. We’ll keep a list of new paths and a map of everything we’ve discovered. The map uses the same keys as the frequency table. This time we care only about membership, so each value is `()`.

```
let discover state path =
  let (seen, fresh) = state in
  match Map::get path seen {
    case Some _ -> state
    case None ->
      let next = seen | Map::insert path () in
      (next, [path, ..fresh])
  }
```

Trace the first three calls. The list grows at the front. When the fourth link points to About again, its key is already in the map. We return the whole state unchanged.

```
let home = {"/": ()}
let first = links "/" | List::fold discover (home, [])
```

```
let pending state =
  let (_, fresh) = state in
  fresh | List::reverse
```

```
pending first
```

Expect `["/about", "/docs", "/contact"]`. Reversing once restores discovery order. Mark a path when you **discover** it. Waiting until the visit finishes leaves just enough time to start it twice.

## 11. Count every link

We want to report the size of the site and the number of links on it. Pass the page reader into this function so we can swap it out later.

```
let visit read state path =
  let (seen, fresh, total) = state in
  let outgoing = read path in
  let (known, added) = outgoing | List::fold discover (seen, fresh) in
  (known, added, total + List::length outgoing)
```

Notice where we count. The length of `outgoing` includes repeated links and links to pages we’ve already seen. The length of `added` tells us something else.

Try the arithmetic with the front page, About, Docs and Contact in that order.

```glia example=503 mode=f scenario=normal input=
let accept total outgoing = total + outgoing
let home = accept 0 5
let about = accept home 2
let docs = accept about 1
let contact = accept docs 0
let report = (home, contact)
```

*Expected value (5, 8)*

Remove Contact from the calculation. The total is still eight. Could you tell from that number whether Contact had been visited?

## 12. Stop when the work runs out

```
let rec crawl read seen total work =
  match work {
    case [] -> (List::length (Map::entries seen), total)
    case [path, ..rest] ->
      let (known, next, count) = visit read (seen, rest, total) path in
      crawl read known count next
  }
```

```
crawl links home 0 ["/"]
```

Expected `(4, 8)`. Here we use the list as a stack. We take one job from the front and put new discoveries ahead of the remaining jobs. Contact goes first after the home page. Another traversal might visit About first and finish with the same totals.

| Page just read | Pages left to read | Links counted |
| --- | --- | --- |
| / | /contact, /docs, /about | 5 |
| /contact | /docs, /about | 5 |
| /docs | /about | 6 |
| /about | none | 8 |

**Make it a command.** Copy `links`, `discover`, `visit` and `crawl` into **crawl.glia** in that order. Append this entry point.

```
let main () =
  let (pages, total) = crawl links {"/": ()} 0 ["/"] in
  IO::println stdout f"{pages} pages, {total} links"
```

```sh
ww run crawl.glia
```

Change Contact to link to itself. Predict the output before running it again. You should get four pages and nine links. Restore the original before continuing.

**Keep the binary.** If you want to send this finished command to another machine, compile it once and run the resulting file.

```sh
ww glia compile crawl.glia -o crawl.wasm
ww run crawl.wasm
```

The other machine needs permission to run the component. It doesn’t need your source file. In Part V we’ll give it a smaller job, reading one page at a time.

[Next · Read a web page →](/docs/tutorials/web/)
