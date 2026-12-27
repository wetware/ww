# Absence and failure

## Is a missing block a failure?

Ask a store for B. There are several ways to come away empty-handed, and each calls for a different decision.

| What happened | What you know |
| --- | --- |
| The store replied that B was absent. | You can look elsewhere. You have an answer from this store. |
| The request timed out. | You have no answer. The store might have B. |
| You had no reference to the store. | You couldn’t send this request in the first place. |
| The store returned bytes that failed verification. | You received a reply. You can’t use those bytes as B. |

Suppose you record every timeout as “absent” in the local inventory. After a temporary outage the downloader will confidently skip the very peer that holds the last piece.

That’s why a lookup can return an optional value and still have a typed failure. The option describes the answer. The failure tells you why you couldn’t obtain one. [The scope of attempt](/docs/reference/types/#typed-failures) determines where your program gets to make that distinction.
