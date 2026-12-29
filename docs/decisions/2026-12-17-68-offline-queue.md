# List sync: the offline edit queue

Issue #68, decision 3. Code: `crates/service/src/listsync/queue.rs`; table `list_edit_queue` in `0001_init.sql`.

## Context
The desktop's list editor changes an entry locally at once. AniList may be unreachable then, and the entry may change on AniList (another app, the website) before the edit is sent.

## Decision
Owner (#68, 2026-12-17):
- Edits made without a connection are queued and sent when it comes back.
- On a conflict, the newer change wins by AniList's `updatedAt`.
- A local edit that loses is dropped with a notice naming the entry and what was dropped (`Notice` carries the series, the id and the dropped `Edit`; the UI writes the sentence).
- A queued edit AniList refuses (for example, the entry was deleted) is dropped with a notice.

Agent:
- **Queueing (`queue_edit`)** checks the edit first: not empty, valid by `anilist::check_update` (the checks `save_full` makes), the series has an AniList ID (the `external_ids` row in namespace `anilist`, `entry = 1` first), and a new entry has a status. A refused edit writes nothing. Checking on entry means a permanent validation error cannot loop in the queue.
- The edit is applied to `series_list_entries` at once (`list_updated_at` stays) and to `series.list_status`/`progress`, and merged into one queued edit per entry, field by field (a later value wins). NULL columns are "not part of the edit", so empty notes and a score of 0 can be queued. `queued_at` is the last edit's time; `base_updated_at` is the entry's `list_updated_at` as the first queued edit saw it.
- **Flushing (`flush`)** reads the whole list once (all statuses), not one request per entry; if that fails nothing changes. Then, oldest edit first:
  1. No remote entry and a base: the entry was removed on AniList. The edit is dropped (`Removed`) and the local entry deleted. Without a base the show was added offline and the edit is sent.
  2. Remote `updatedAt` later than `queued_at`: AniList's change wins (`Newer`) and the remote entry is written locally.
  3. Otherwise (an equal second counts as local) the edit is sent with `save_edit`. Only the edited fields are sent, so a remote change to other fields survives a local win. The answer is written locally. `NotFound` is a refusal: dropped (`Refused`). Any other error is taken as offline: the flush stops and that edit and the rest stay queued (`kept`).
- Each edit's local writes and its queue row change commit in one transaction, so a crash never sends an edit twice and forgets the result.
- A queued status change does not change monitoring; the next sync does.
- The UI and the triggers (app start, hourly, reconnect, the Sync button) come later.

## Rejected
- **Last write wins without comparing times:** silently overwrites a newer change made elsewhere.
- **One JSON column for the edit:** one nullable column per field keeps the merge in SQL and the rows readable.
- **One list request per entry:** a long offline session would cost one request per edited show; one list read serves them all.
