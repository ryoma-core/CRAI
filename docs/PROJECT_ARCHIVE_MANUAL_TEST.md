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
