# Project Lifecycle and Archive Manual Verification

These checks validate the project registration, persistent project archive, and deletion flow after deploying the matching CRAI frontend and backend revisions.

## Preconditions

- Start the CRAI backend against disposable User and Agent SQLite databases.
- Start the frontend against that backend.
- Use a disposable directory as the registered project root. Do not use a production workspace for deletion checks.
- Confirm the frontend and backend are from the same `master` revision.

## Project registration and archive

1. Register the disposable directory as a project.
2. Confirm the project appears in the Projects workspace.
3. Confirm a project-owned archive appears for that project.
4. Open the project chat from the project card.
5. Send a message and wait for the assistant response to finish.
6. Navigate away, return to Projects, and open the same project chat again.
7. Confirm the conversation and its messages are still present.

## Archive protection

1. Open the Archives workspace.
2. Confirm the project-owned archive is labeled as project-only.
3. Confirm no standalone Delete action is offered for that archive.
4. If testing the API directly, verify that deleting a project-owned archive does not delete it. The archive deletion endpoint only accepts archived conversations with `project_id IS NULL`.

## Project deletion

1. Return to Projects and select the disposable project.
2. Use the project Delete action and confirm the destructive-operation prompt.
3. Confirm the project card disappears immediately after the DELETE request succeeds.
4. Refresh the page and confirm the project remains absent.
5. Confirm its project-owned archive and conversation messages are absent.
6. Confirm the DELETE response reports `deleted: true`.
7. If Snapshot blob garbage collection fails, confirm the DELETE response remains successful and includes a non-null `cleanup_warning`. This warning represents post-commit maintenance, not a failed project deletion.

## API smoke checks

With the backend running locally:

- `GET /api/projects` lists registered projects.
- `GET /api/archives` lists archived conversations, including project-owned archives.
- `DELETE /api/projects/{id}` removes the project and its project-owned conversations.
- `DELETE /api/archives/{id}` must not remove a project-owned archive.

## Verification record

- Automated frontend build: not run from the GitLab connector session.
- Automated Rust tests: not run from the GitLab connector session.
- GitLab CI/CD: intentionally not run or modified.
- Manual checks above remain to be performed against the deployed CRAI instance.


## Additional API boundary and failure-path checks

### Project creation across split databases

The Agent DB stores project metadata while the User DB stores its persistent archive conversation. These files cannot share one SQLite transaction.

1. Register a project and confirm both the project row and its project-owned archive exist.
2. In a disposable test database only, force the User DB archive insert to fail (for example, temporarily make the User DB unavailable after the Agent DB project insert).
3. Confirm the Backend attempts a compensating delete of the Agent DB project row.
4. Confirm retrying the same project path does not return a duplicate-project conflict caused by a half-created project.
5. If compensation itself fails, inspect the explicit error text and reconcile the project row and archive manually before retrying.

### Conversation ownership invariants

1. Save a project conversation with `project_id` set and `is_archived: false`.
2. Confirm the saved conversation still appears in `GET /api/archives` with `is_archived: true`.
3. Attempt `POST /api/archives/{project-conversation-id}/restore`.
4. Confirm the request is rejected as not found and the project conversation remains archived.
5. Attempt `DELETE /api/archives/{project-conversation-id}`.
6. Confirm the project-owned archive cannot be independently deleted.
7. Open a personal archive and a project archive, then compare the returned `conversation.project_id` with the archive list item. The frontend must reject stale/mismatched ownership metadata rather than opening the conversation in the wrong project context.
8. Confirm system-role messages are not rendered as user-authored messages when an archive is opened.

### Concurrency and active operations

Use two browser tabs or an API test client against a disposable project:

1. Start a Patch Batch apply or rollback and wait until its active patch lock exists.
2. Attempt to delete the project.
3. Confirm deletion returns HTTP 409 and leaves the project and archive intact.
4. Allow the patch operation to finish, then retry deletion.
5. Start a conversation save while deleting the same project. The project lifecycle lock must serialize the operations: either the save completes before deletion, after which deletion removes the conversation, or deletion completes first and the save receives HTTP 404. An orphan project conversation must not be created.
6. Rapidly select two projects with different Snapshot counts. A late response for the first project must not overwrite the second project's Snapshot list.

### API response and transport failure handling

Exercise the project/archive screens with a test proxy or disposable backend:

- HTTP 400/404/409 with a JSON `error` field: show the server message.
- HTTP 502 with an HTML/text body: show a bounded response message, not a JSON parse exception.
- HTTP 204 or an empty successful body: do not crash while reading JSON; endpoints that require a response object must still validate the required fields.
- Successful HTTP response with malformed JSON: report an invalid Backend response.
- Backend stopped or connection refused: show a connection failure and preserve the last known UI state.
- Project creation succeeds but a secondary list refresh fails: keep the newly created project visible and report the refresh failure separately.
- Project deletion succeeds but a list refresh fails: remove the deleted card and report that the server-side deletion succeeded.
- Project folder connection: verify the UI displays the canonical `root_path` returned by the Backend, not merely the unnormalized user input.

### Automated checks

Run locally from a clean checkout of the same `master` revision:

```powershell
cd backend
cargo test
cargo fmt --check

cd ..\frontend
npm ci
npm run build
npm run lint
```

There is currently no frontend test script in `frontend/package.json`; the frontend verification above therefore relies on TypeScript/Vite build and ESLint unless a dedicated test runner is added.

## Lifecycle synchronization boundary

The Backend uses an in-process project lifecycle mutex to serialize project creation, project deletion, and conversation persistence. This closes the race for the intended single CRAI Backend process. It is not a distributed lock: do not run multiple Backend processes against the same User/Agent SQLite files without replacing it with a cross-process coordination mechanism.

Project deletion also refuses HTTP 409 while Patch Batch apply/rollback locks are active. Snapshot creation/deletion remains serialized by the existing snapshot storage lock.


### Request body size contract

The frontend allows up to 4 MiB of attached source files, and conversation persistence resends the accumulated message history. The Backend therefore applies a 16 MiB body limit specifically to `POST /api/chat` and `POST /api/conversations`, rather than relying on Axum's smaller default JSON body limit.

1. Send a chat request with attachments whose combined size is greater than 2 MiB but no greater than the frontend's 4 MiB cap.
2. Confirm the request reaches chat processing instead of being rejected by the framework body limit.
3. Save a conversation whose serialized payload is greater than 2 MiB and below 16 MiB.
4. Confirm the conversation is persisted and can be reopened.
5. Confirm payloads above 16 MiB are rejected by the Backend and the frontend displays the HTTP error without a JSON parsing exception.


### Ambiguous network completion and idempotent retries

1. Start a new conversation and send a message.
2. Use a test proxy to drop the connection after the Backend commits `POST /api/conversations` but before the response reaches the browser.
3. Send another message or trigger an Archive save retry.
4. Confirm the frontend reuses the same client-generated conversation ID.
5. Confirm the User DB contains one conversation row for that ID, with the latest complete message set, rather than duplicate conversation rows.
6. For project deletion, drop the DELETE response after the Backend commits. Confirm the frontend re-reads both project and Archive lists and only reports confirmed deletion when both records are absent.
7. Repeat with a project-owned Archive deliberately left behind in a disposable test database. Confirm the UI reports a split-database inconsistency instead of claiming full deletion.
8. Repeat personal Archive deletion with a dropped response. Confirm the refreshed Archive list determines whether deletion completed.



## Cold Archive lifecycle (disposable User DB only)

The Cold Archive is distinct from the existing logical conversation archive.
All Cold Archive API endpoints require the configured `CRAI_CONTROL_TOKEN` in
the `x-crai-control-token` header (32-256 characters).

1. Configure `CRAI_COLD_ARCHIVE_DIR` to a dedicated archive directory. The default
   is `<CRAI_DATA_DIR>\Archives\Cold`.
2. Confirm the User DB contains an old personal conversation with no attachments.
3. Confirm project-owned conversations, attached conversations, and conversations
   associated with an active QueryExecution are excluded.
4. Call `POST /api/cold-archives/compact` with
   `{"older_than_days":180,"limit":10}`, Content-Type JSON and the control-token header.
5. Confirm the API reports archive IDs and counts, the source conversation is absent
   from the live conversations table, and one catalog row plus one `.jsonl.zst` file exist.
6. Call `GET /api/cold-archives/{archive_id}/verify` and confirm both SHA-256 values
   and record count. A tampered archive must be rejected and marked corrupt.
7. Call `GET /api/cold-archives`, then
   `GET /api/cold-archives/{archive_id}/conversations` to obtain the original
   conversation ID and its original logical archive state.
8. Call `GET /api/cold-archives/search?q=<encoded-term>` and confirm the archived
   message is returned with archive ID and SHA-256 provenance.
9. Call `POST /api/cold-archives/{archive_id}/conversations/{conversation_id}/restore`.
10. Confirm original conversation/message IDs and Evidence Envelope values are
    restored, QueryExecution message references are relinked, and the archive file
    remains unchanged.
11. Repeat restore and confirm HTTP 409 rather than overwriting live data.
12. Set `CRAI_COLD_ARCHIVE_AUTO_COMPACT=true` only after manual verification;
    the background worker waits 24 hours before the first automatic pass.

The compaction API is destructive to the live conversation rows after the archive
file and catalog transaction are prepared. Use only disposable data until the
Windows recovery and restore tests pass. Automatic compaction is disabled by
default. Project conversations, conversations with attachments, and active or
unknown QueryExecution states remain in SQLite. QueryExecution and retrieval audit
rows remain in SQLite; the archive preserves the message-to-execution links so
restore can reconnect them.


The manual archive endpoint returns \`deferred_by_limit\` separately from
\`skipped_active_or_unsupported\`. The first count represents eligible conversations
left for a later batch because the request limit was reached. The second represents
old personal conversations excluded by attachment, active-execution, project, or
archive-state constraints, plus items that failed a per-conversation archive attempt.

The UI uses the same session-only \`crai-control-token\` configured in
Intelligence → Security. It never persists the control token beyond the browser
session. The archive search endpoint uses exact lexical terms from its bounded
catalog index; it is not a semantic/vector search.
