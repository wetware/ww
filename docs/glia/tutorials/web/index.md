# Read a web page

Our crawler knows nothing about HTML. All it asks of `read` is a list of destinations. Let’s see how much of the web we can fit behind that one function.

*Library sketch.* The following examples propose standard-library operations for HTTP, HTML and URLs. The fixtures are local. The notebook makes no network requests.

## 13. Start with a document

Imagine our home page arrived as HTML. Save this sample as **home.html**.

```html
<!doctype html>
<title>Field notes</title>
<a href="/about">About</a>
<a href="docs#start">Read the guide</a>
<a href="./contact">Contact</a>
<a href="/about#team">Meet us</a>
<a href="/docs">Docs</a>
```

The front page has five links. Two are relative. Two point at sections. We want to visit a document once even if two readers chose different sections.

```
let hrefs body =
  body | Html::parse | Html::select "a[href]" | List::map (Html::attribute "href")
```

In this sketch the selector requires the attribute, and the attribute reader returns its decoded text. Work on one small string before using the file.

```
hrefs "<a href='docs#start'>Read</a>"
```

Expect `["docs#start"]`. Try adding an anchor without an `href`. The result should be unchanged. An HTML parser understands quoted values, entities and comments. Searching the source for `href=` would even find the example inside a comment.

## 14. Which links belong here?

Use the page’s final URL as the base for our sample. A browser also accounts for a document’s `base` element. Our four pages don’t use one.

```
let destination base raw =
  raw | Url::resolve base | Url::without_fragment

let destinations base body =
  hrefs body
  | List::map (destination base)
  | List::filter (Url::same_origin base)
  | List::map Url::path_and_query
```

```
let base = Url::parse "https://field.example/"
```

```
destinations base "<a href='docs#start'>Guide</a>"
```

Expect `["/docs"]`. Try these values in place of `docs#start`.

| Link | Result | Why |
| --- | --- | --- |
| `/docs#install` | `["/docs"]` | Another section of the same document |
| `/docs?page=2` | `["/docs?page=2"]` | The query can select different content |
| `https://other.example/docs` | `[]` | A different origin |
| `//other.example/docs` | `[]` | Inherits the scheme, changes the host |

Now try `"../contact"` against `https://field.example/docs/start`. This is where our first string interpolation runs out of road. Resolution has rules for directories, absolute paths and changes of origin.

**Check your work.** Pass the contents of `home.html` to `destinations base`. You should recover the original five paths, including both repeats. Leave deduplication to `discover`. It knows what the rest of the crawl has already visited.

## 15. Give the reader an HTTP client

Choose a client limited to reading the fixture origin. For this exercise, use a small response limit, refuse redirects and accept only successful HTML responses. The client must enforce the destination restriction even when handed an unexpected URL.

```
let read_page client base path =
  let url = Url::resolve base path in
  let body = Http::get_html client url in
  destinations url body
```

Here `Http::get_html` represents a checked read under that policy. It can fail. The client is a capability supplied by the caller. Importing the HTTP module gives you names for operations. It gives you no connection to a server.

To try the same program without a server, give a test reader the four documents below. Use the contents of `home.html` for the first row.

| Request | Successful HTML body |
| --- | --- |
| `/` | The five links above |
| `/about` | `<a href="/docs">Docs</a><a href="/">Home</a>` |
| `/docs` | `<a href="/contact">Contact</a>` |
| `/contact` | `<p>Write to us.</p>` |

With that client bound as `fixture`, use the same crawler.

```
let read = read_page fixture base
crawl read {"/": ()} 0 ["/"]
```

Expect `(4, 8)`. Supplying two arguments left one slot for a path. You didn’t need to change a line of `crawl`.

## 16. Let failures travel

Make the fixture fail on Contact. A successful visit to Contact returns `[]`. A failed visit leaves the crawler with unfinished work. Treating both as an empty list would make the crawl look complete.

```
attempt (read "/contact")
```

With the original response, expect `Ok []`. With the failing reader, expect `Error` carrying the reason. Put `attempt` around the whole crawl instead and the first escaping failure stops the traversal. Put it around one read and you can choose to retry only that page.

The same applies to malformed links. As written, a failed URL resolution can stop the page. If you want a report for every link, move the boundary inside the callback.

```
let inspect base body =
  hrefs body | List::map (func raw -> (raw, attempt (destination base raw)))
```

Each result now carries the input that produced it. Apply your origin policy to the successful URLs before scheduling them.

The type of a successful answer stayed the same when we replaced `links` with `read`. The effects changed. Marking a helper `!pure` rules out fetching a page through a callback, even when the response happens to be cached. Catching a failure can’t undo an HTTP request.

[Next · Give a worker a job →](/docs/tutorials/workers/)
