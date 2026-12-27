# Tidepool HTTP workload

The five HTML files are canonical response bodies. Treat them as exact UTF-8 bytes.
Retain single-quoted anchor attributes, repeated links, document order, and the
absence of a trailing newline. Response status and headers are separate from the
body. Verify the pinned bytes with `shasum -a 256 -c SHA256SUMS` from this directory.

| Path | File | Status | Destinations in document order |
| --- | --- | ---: | --- |
| `/` | `index.html` | 200 | `/about`, `/docs`, `/contact`, `/about`, `/docs` |
| `/about` | `about.html` | 200 | `/docs`, `/` |
| `/docs` | `docs.html` | 200 | `/contact` |
| `/contact` | `contact.html` | 200 | None |
| `/missing` | `missing.html` | 404 | None |

Starting at `/`, the baseline reaches four successful pages and counts eight
links. Probe `/missing` separately. For a broken-link test, add one link to
`/missing` in a disposable copy. Expect four successful pages, nine links and one
missing path. Count only the accepted result for each job across retries.

Live fetch tests use loopback and a 64 KiB total response-body limit. Keep the
canonical fixture unchanged when constructing oversize or failure variants.
