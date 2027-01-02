# Preview and pin prompts

Use a private terminal. A preview prints repository text, including scoped instructions and any selected files. Factory scans the complete prompt before writing to standard output. A secret that fails the run's scan also stops the preview. Use the same configuration as the run for agent imports, named decision sources and local secret exceptions.

```sh
metaphor-factory prompt preview --policy policy.json --task task.md --role implement --revision HEAD
metaphor-factory prompt preview --policy policy.json --task task.md --role review --root . --scope src --revision HEAD
```

Factory reads committed blobs at the requested revision. The defaults are the current directory, scope `.` and revision `HEAD`. The preview makes no tracker or provider calls and runs no gates. It shows the first role prompt for the supplied task. A bug fix starts with reproduction and a tests-first refactor starts with characterization. A review uses `null` for the missing validated handoff and check assessment, and an empty patch. Preview the base commit to see the same guidance and file permissions as the review call. The live prompt names the tested commit on the `Revision:` line and identifies the base commit in the guidance section. Report previews include the scoped files and omit previous provider replies. Security check results are empty. A live run adds evidence, decisions and feedback as they become available.

The runner adds a `Write scope:` line before the implementation body. It lists allowed paths and protected check files even when the operator replaces that body. The line counts toward the 256 KiB combined prompt limit. A task near that limit may need to be shortened. Planning uses the same context. Bug reproduction and behaviour description narrow the write scope to test paths. Those test-only steps stop immediately on a scope violation. Fixes, refactoring and other implementation steps can use `scope-repair` to undo ordinary out-of-scope edits before staging, within the shared gate budget. The repair prompt lists paths as untrusted JSON and asks for the original report format again. A substitute sees the same write scope. A path named only to the previous implementer can be corrected again if budget remains.

Gate and review repairs share a [test rule](local-audit.md#gate-repairs). The implementer may correct a faulty test this run added in a dedicated Rust, TypeScript or PHP test file, keeping its name and what it proves. Bug fix and refactoring runs keep tests locked even if the reviewer asks for an edit. The owner then registers a new run.

Only the gate repair prompt offers a retry without edits when the failure is unrelated to the change. Runs started with either earlier version 3 wording keep their original repair prompts on resume.

## Override a body

The [index](../src/prompts.rs) lists each ID, provider role and required variables. Factory embeds [version 3](../prompts) in the executable. Unchanged template files retain their earlier filenames. Copy the body for the chosen ID and keep each of its `{{name}}` variables exactly once. Factory rejects unknown, missing and repeated variables. It treats inserted values as literal text. The runner supplies the [fixed instructions](../prompts/runner) separately, including write restrictions, tool limits and warnings about untrusted material.

For example, save this body as `implement.txt` with LF line endings and a final newline.

```text
Revision: {{revision}}
Scope: {{scope}}

Prefer a focused change.
Task:
{{task}}
```

Add this field to the operator policy. Relative paths use the working directory of the CLI. An absolute path avoids ambiguity for queue workers.

```json
{
  "prompts": {
    "implement": {
      "path": "implement.txt",
      "version": "3",
      "sha256": "755d6990304023342b3e8c36513efca648e9ccca9d2c50257dd629c4e1099533"
    }
  }
}
```

Use a regular UTF-8 file up to 64 KiB. Check the exact bytes with `shasum -a 256 implement.txt`. Give each revision a short public version label. A missing file or changed digest stops policy loading. Factory holds the verified text in memory while the run is active. Resume checks the template set including fixed instructions. Restore the original files and executable to continue after a mismatch.

## Inspect a run

Set `"prompts": {}` to record identities for embedded defaults. The plan lists the available templates. Context snapshots and `run audit <id>` show the template IDs, roles, versions and body hashes used by each role or attempt. The audit excludes compiled prompts and local template paths. Omitting `prompts` preserves the existing audit format.

Factory masks the first byte of a section marker only at the start of a line in untrusted input. It recognizes carriage returns and Unicode line separators as well as newlines. Inline text and markers after a diff prefix stay intact. This keeps file budgets and line numbers stable.
