# Workspaces and spaces

A workspace groups projects for one client or for your own work. A space is one Git checkout. A **configured workspace** in `factory.json` still means a named root folder. A **target** is the configured workspace and project used with an environment to run a task. Always check the target in `space show`. A registered checkout can keep an existing target with a different name.

## Register three projects

Start in the folder containing your Factory configuration. This example assumes three existing Git checkouts, two registered DIT trackers named `product` and `personal`, and no configured targets for these folders. The client projects deliberately share the product tracker.

```sh
metaphor-factory workspace add studio --client "Example studio"
metaphor-factory workspace add own --own
metaphor-factory space detect ./api
metaphor-factory space add ./api --workspace studio --tracker product
metaphor-factory space add ./shop --workspace studio --tracker product
metaphor-factory space add ./notes --workspace own --tracker personal
metaphor-factory workspace list
metaphor-factory space list --workspace studio
metaphor-factory space show studio/shop
metaphor-factory space rules studio/shop
```

Detection reads the canonical Git root, existing targets, nearby `metaphor.yaml` files and the DIT workspace list. It proposes the folder name and, when neighboring spaces point to just one workspace, that workspace. A tracker at the checkout wins. Otherwise a single tracker in the same Metaphor folder is selected. Check `missing`, `problems` and the choices before adding. Detection and listing leave an absent state directory or an older database alone.

Supply `--name` for a different space name. Use letters, digits, dots, underscores and hyphens, start with a letter or digit and keep names within 48 bytes. Use `--tracker NAME` to select an existing tracker or `--no-tracker` to leave it unbound. If the folder holds a manifest listing other projects, add a listed checkout or explicitly select the enclosing folder with `--project .`. Clone missing projects first.

Factory links a unique configured target when possible. A configured workspace already linked to another client stays with that client. For a new target Factory records a definition with the registry workspace and space names. It uses the manifest project name internally or selects the Git root directly. The environment defaults to `local`. Choose a different one with `--environment`. Every registry change accepts `--operator NAME`. Factory records it in [protected history](protected-history.md). Keep the client label and connection reason to one line each. Each can use up to 300 bytes.

`workspace add` and `space connect` show the workspace. `space add` and `space move` show the space. Check the target and tracker in the answer.

## Connect projects and run a task

```sh
metaphor-factory space connect studio/shop studio/api --reason "Shop calls the catalog API"
metaphor-factory workspace show studio
metaphor-factory space connect studio/shop studio/api --reason "Shop calls the catalog API" --share-memory
```

The first space uses the second. Repeating the command replaces the reason, both sharing permissions and the entire contract list. Repeat each flag and path you want to keep. A link can only join spaces in one workspace. Review the [solution sharing settings](solutions.md) before allowing memory in either direction.

Select a project for each run using the target shown by Factory. If the spaces belong to different workspaces or use different sign-in folders, first [choose sign-ins](#choose-sign-ins), configure an [isolated worker](continuation.md#isolated-workers) and use a compatible policy. The example assumes the registration returned run ID 1.

```sh
metaphor-factory run register --tracker product --issue 1
metaphor-factory run execute 1 --workspace studio --project shop --environment local \
  --base "$(git -C ./shop rev-parse HEAD)" --task task.md --policy policy.json
```

A new enqueue must pass the same checks. An existing queue entry held as `isolation_required` remains eligible for the next worker pass. Correct the worker configuration or sandbox permissions and repeat `metaphor-factory queue work`. A watching worker checks registrations on each selection. Restart it to reload changed configuration. Changed approved inputs still require the usual queue input checks.

## Contract warnings

The shop uses the catalog API. To warn the shop when the API changes, name files or folders in the API repository.

```sh
metaphor-factory space connect studio/shop studio/api --reason "Shop calls the catalog API" \
  --contract schema/catalog.json --contract public/types
metaphor-factory space warnings
metaphor-factory space acknowledge 1 --operator owner
metaphor-factory space warnings --all
```

Use up to 50 repository-relative paths of at most 300 bytes each. Separate components with `/`. Avoid empty components, `.`, `..` and control characters. Factory ignores case and removes duplicates. It lists paths missing at HEAD in `contracts_not_found`. Check the spelling. A future file can still match.

Only changes delivered through Factory count. On the first delivery of an approved change in `studio/api`, Factory warns `studio/shop` once if any file matches. A folder covers all its descendants. Both names of a rename count. A pull request triggers the warning when it opens. Merging it adds no second warning. Changes in the shop do not warn the API. Warnings stay within the workspace and never start, queue, hold or change work.

`workspace show` and `workspace list` show the paths in `connections[].contracts` and open warnings in `contract_warnings`. Empty fields are omitted. `space warnings` lists open warnings across workspaces, even after disconnection or removal. A move keeps the warning. If the original workspace or dependent space is gone, `registered` is false.

Use the warning ID with `space acknowledge`. Only acknowledgement closes it. Use `--all` to see the first operator and time. The optional `later_run_id` identifies the newest run in the dependent space that started after the warning, passed the checks required for approval and is awaiting approval or approved. It does not prove that the run tested the changed contract.

## What is separated and what is not

- **Code.** Factory rejects nested checkouts and shared Git storage across workspaces. A registered run requires an unattended worker when another space belongs to a different workspace or uses a different sign-in folder, even within one workspace. A broken folder reference still counts. A machine selection and an unset space both count as having no folder. A connection that shares the same folder does not by itself require a worker. Gates run offline with only the worktree mounted. Before dispatch, Factory tests the Codex implementer's permission profile, including a private read probe against Git HEAD in every other existing registered checkout. This checks specific files on this machine. For confined runs, Factory refuses `--with-metaphor-brief`, Codex review, planning and report roles, unverified generic command isolation, host tool servers and decision sources overlapping another workspace. Decision sources must also stay outside registered sign-in folders and cannot contain them. Claude limits file tools through its own `--restricted` option. Factory checks availability of the option and relies on Claude to enforce it.
- **Host programs.** Local runs without confinement can still read host files. Codex workspace write restrictions alone allow reads elsewhere. Operator-started previews, release checks, weekly checks and change set tests execute reviewed code on the host. An unregistered project has no workspace boundary. Register all projects that need protection and keep operator files and task inputs trusted.
- **Memory.** Cross-project solution suggestions require both the existing operator permissions and an explicit memory connection if either checkout is registered. Disconnecting revokes that connection for future dispatches. A connection grants no filesystem access.
- **Sign-ins.** Factory selects a provider home by checkout. The sandbox test also checks markers in private sign-in directories, including the current one, and existing machine provider homes.
- **Trackers.** A bound tracker must match both its name and canonical folder. An unbound space cannot use another workspace's tracker. The selected issue text can enter the prompt. Keep unrelated clients out of the tracker.
- **Rules.** A registered space inherits the optional rules of its workspace. With any entries configured, `separation.rules` reads `inherited_from_workspace`. Otherwise it reads `not_inherited_from_workspace`.
- **Cost.** Factory counts spending by space and adds it up for each workspace. Spaces using the same provider home share its pauses and waits.

## Choose sign-ins

An unregistered checkout always uses the machine account. Registered spaces default to the machine account only while one workspace contains spaces and nobody has selected or shared a sign-in. As soon as one space selects or shares a sign-in, or a second workspace contains spaces, every registered space needs an explicit choice. Set a folder, share a sign-in through a connection or use `--machine`. Factory refuses runs for spaces that still need a choice. Only one workspace can use the machine account. Empty workspaces do not count.

Choose a permanent, separate folder outside Git checkouts, Factory state, `/tmp` and the machine provider homes. Use the absolute physical path. Factory rejects links, overlapping folders, other owners and group or other access. Create the top folder with mode `0700`. Each printed login command creates the private subfolders it needs.

```sh
umask 077
mkdir -p -m 700 "$HOME/sign-ins/studio-api"
folder="$(cd "$HOME/sign-ins/studio-api" && pwd -P)"
metaphor-factory space sign-in studio/api "$folder"
metaphor-factory space connect studio/shop studio/api --reason "Same development account" --share-memory --share-sign-in
metaphor-factory space sign-in own/notes --machine
```

Run the login commands printed by the first sign-in command yourself. Factory stores the folder reference and never performs a login. Codex uses file credentials. Claude uses both `CLAUDE_CONFIG_DIR` and `ANTHROPIC_CONFIG_DIR`. Keep the exact spelling of the printed paths because Claude uses the folder text to choose its keychain item. A host generic CLI cannot use a private folder. A verified offline container can still run without a sign-in.

GitHub is optional. For GitHub operations use HTTPS and the printed `gh auth login --insecure-storage` command. **This stores a readable token in the folder and protects it less than the system keychain.** Factory cannot establish which folder owns a keychain token. It requires an active github.com login from that folder's `gh/hosts.yml`. Keep that regular file private with mode `0600`. Pull requests and GitHub CI gates require this before provider dispatch.

Sharing is directional. The source must have its own folder or an explicit machine selection. A consumer cannot have another source or its own selection. To stop sharing, repeat the connection without `--share-sign-in` or disconnect it. After disconnecting, the borrower needs a new choice while the source still has a selection. To clear a selection, run `metaphor-factory space sign-in studio/api --clear`. The response tells you which sign-in applies now or why runs are refused. An active run blocks changes, including changes to a sign-in it borrows. A queued run can wait for repair. Clearing, replacing or removing a registration leaves the folder and credentials in place. Revoke credentials yourself when retiring them.

Use `metaphor-factory providers check --policy policy.json --space studio/shop` for a synthetic check that may spend tokens. Omitting `--space` uses the machine sign-in. In the overview, `sign_in.source` is `own`, `shared`, `machine` or `refused`. Check `space`, `folder`, `message` and `also_used_by` for the source and other users. This describes the selection. It cannot verify who owns a login or whether two folders hold different accounts. **If two folders hold the same account, Factory counts their limits and waiting times apart although the provider counts them together.** Operator budgets for each provider entry remain unchanged.

The folder setting does not isolate managed Claude settings on the machine, SSH keys or agents, deployment tools, notification programs, unregistered projects or programs started by the operator. Keep host code trusted. Separate machine users may be necessary for those operations.

## Read the overview

`metaphor-factory workspace list` shows all workspaces. Here is an example with one space and a cap of two attempts.

```json
{
  "version": 1,
  "read_at": "2027-01-02T10:00:00Z",
  "workspaces": [{
    "name": "studio", "client": "Example studio", "added_at": 1798848000,
    "runs_moving": 0, "decisions_waiting": 1,
    "spend_today": {"day": "2027-01-02", "cost_usd": 0.25, "calls": 2, "calls_without_cost": 1},
    "limits": {
      "attempts": {"limit": 2, "used": 2, "left": 0, "reached": true, "complete": true, "reason": null},
      "cost_usd": null, "tokens": null, "sessions": null, "wall_seconds": null, "providers": []
    },
    "spaces": [{
      "name": "shop", "workspace": "studio", "folder": "/projects/shop",
      "sign_in": {"source":"machine","space":"studio/shop","folder":null,"message":"Uses the machine sign-in.","also_used_by":[]},
      "folder_state": "ready", "message": null, "added_at": 1798848060,
      "target": {"workspace": "studio", "project": "shop"}, "tracker": "product",
      "runs_moving": 0, "decisions_waiting": 1,
      "spend_today": {"day": "2027-01-02", "cost_usd": 0.25, "calls": 2, "calls_without_cost": 1},
      "limits": {
        "attempts": {"limit": 2, "used": 2, "left": 0, "reached": true, "complete": true, "reason": null},
        "cost_usd": null, "tokens": null, "sessions": null, "wall_seconds": null, "providers": []
      }
    }],
    "connections": []
  }],
  "separation": {
    "code": "not_required", "memory": "by_connection",
    "sign_ins": "one_account_per_provider_shared_by_all",
    "rules": "not_inherited_from_workspace", "cost": "counted_per_space_account_shared"
  },
  "unassigned": {
    "runs_moving": 0, "decisions_waiting": 0,
    "spend_today": {"day": "2027-01-02", "cost_usd": 0.0, "calls": 0, "calls_without_cost": 0}
  }
}
```

`spend_today` counts calls that started today in local time. It skips attempts that never started. Each call goes with its run. Add the workspaces and `unassigned` to compare with the total in `metaphor-factory spend`. Provider limit probes belong to no space. The spending report lists them separately under `limit_checks`.

With no calls, cost is zero. If no call reported a price, cost is `null`. Otherwise the amount adds the known prices. Check `calls_without_cost` for gaps. In this example only one call reported a price.

`limits` shows the configured `project` caps. Factory uses lifetime totals for the checkout. The same counters decide whether the next call may start. They include reservations for running reviews. Sessions count calls still running. The `providers` list shows caps for individual provider entries. A metric is `null` when it has no cap. A `null` value for `used` means no usage was reported for that metric. If `complete` is false, read `reason` before relying on `left`.

The workspace field `limits` adds up the project caps and usage of its current spaces. One space can reach its cap while a sibling still has room. Check `reached` on the space before starting work.

## Set workspace rules

Use the registered workspace name from `workspace list`. Factory matches the run's project root to the registered checkout. Every space in that workspace inherits its entry, even when the configured target has another name. Unregistered folders get no workspace rules.

```json
{
  "workspace_rules": {
    "studio": {
      "guidance": "rules/studio.md",
      "protected_paths": ["deploy"],
      "blocking_severity": "major",
      "dependency_review": true
    }
  }
}
```

Each field is optional. An entry must have an effect. Keep both the operator's `factory.json` and the guidance file outside Git checkouts as regular files with one link. The guidance path is relative to the settings file. Use nonempty UTF-8 text up to 64 KiB without NUL characters or secrets. Project secret exceptions do not apply.

Guidance is an instruction to a model. It gives no guarantee. For example, `rules/studio.md` might say “Give a short example for each new public command.” Factory places it before repository and folder guidance. More local guidance wins for style and process only. It cannot lift a prohibition.

Factory enforces only three safety rules in this setting.

- `protected_paths` blocks creation, edits, deletions and renames at or below the listed repository-relative paths. Use normal components without control characters. Matching ignores case. A wider `write_paths` cannot grant access. Change the task or ask the operator to change the rules, then register a new run.
- `blocking_severity` uses the stricter threshold. From strictest to least strict the levels are `nit`, `minor`, `major` and `critical`.
- `dependency_review: true` enables dependency checks and ignores the project's allow list.

This setting does not supply approval presence (already global, with an administrator requirement), shared `workspace_limits`, gates, timeouts, sensitive variables, secret exceptions, integration mode or provider choice.

Use `space rules studio/shop` to inspect the sources, precedence, shared limits and root instructions at HEAD. The output can include private guidance. `workspace show studio` and `workspace list` summarize rules without the text. `plan`, `prompt preview` and `context explain` use the checkout at `--root`. The console's Team page reads the policy file alone. Its values exclude workspace rules. Use `plan` to see the effective settings.

An unknown name in `unknown_rules` blocks new work everywhere and blocks `run resume`. Correct the name or register the workspace. Remove its entry before removing a workspace. A damaged guidance file blocks new work only in its workspace.

A queued entry gets a `workspace_rules` hold before the claim if Factory cannot read the guidance or every allowed write path is now protected. Other entries can run in the same pass. Check the event's `problem` field. Repair the file or check the task and policy against the protected paths. The worker retries on its next pass. Restart watching workers after changing `factory.json`. Repairing the guidance file alone needs no restart.

A started run that proposes a change to a protected path stops with code `workspace_protected`. Its saved rules still apply. Revise the task or ask the operator to change the protection, then register a new run.

Queued work takes the rules in force at dispatch. A started run keeps its saved rules through retries and integration. Reports start over with current inputs after a hold and record the full rules in the finished private report. Write restrictions do not apply to reports.

## Set a shared workspace limit

Add `workspace_limits` to the operator's `factory.json`. Use the registered name from `workspace list`. The `workspaces` setting describes target folders and can use different names.

```json
{"workspace_limits": {"studio": {"total": {"cost_usd": 200}, "day": {"cost_usd": 25, "attempts": 40}}}}
```

All spaces in `studio` share $200 across recorded calls and $25 or 40 attempts per local day, whichever daily limit they reach first. Either window can be omitted. Both accept the [provider limit measures](local-audit.md#provider-limits). The day starts at local midnight. Attempts, tokens and prices belong to the day the call started. Wall time counts only the part since midnight.

Factory checks these limits alongside the other limits before each call. A running call can finish above a limit. At the limit, Factory holds the next run that tries to make a call in that workspace. Other workspaces can continue. Check `workspace_limits` in `workspace list` or `workspace show studio`. Each configured window shows usage, remaining amounts, `calls` and `calls_without_cost`. Missing prices leave the cost incomplete. Estimates do not compare workspace limits. Incident explanations by the watcher do not count toward any workspace limit.

- Adding a space counts all recorded calls for its checkout identity, including calls before registration. Moving it preserves that identity.
- Removing a space keeps calls started through the recorded removal time. New calls from the unregistered folder have no workspace limit. For older removals recorded against `registry`, Factory can count those calls only while the private removal details are available.
- If the same checkout joins another workspace, the earlier calls count in both. Adding it back to the original workspace counts each call once.

The stop text names `run raise-limit --scope workspace` or `--scope workspace-day` when a shared workspace limit blocks the retry. The increase applies to one run in that workspace. If the current budget permits another call, for example after midnight or after the run leaves the workspace, the stop text names `run release-limit`. Enter the command in your own terminal and confirm the run ID.

An unknown name blocks dispatch in every project. Check `unknown_limits` in `workspace list`, then correct the name or add the workspace. Restart watching queue workers after changing the operator file.

To rename a workspace, stop the workers first. While the limit is out of the operator file, these spaces have no shared workspace limit. Remove the limit, remove the spaces and workspace, then register the workspace and its spaces under the new name. Set the limit for the new name before restarting the workers.

All calls for spaces registered under the new name count there, including calls made before the rename. Calls for spaces you removed for good stay with the old name.

## How older runs are counted

The overview counts active work only while a process holds a run or attempt lease. Waiting decisions use the same evidence as the queue. Each workspace sums its spaces. Unknown counts appear as `null`.

Factory compares the target in the queue request or direct run record with the checkout identities on attempts. With no attempt identities it uses the target if registered. Otherwise every identity must agree on one space, and a registered target must agree with it. Missing or contradictory evidence goes to `unassigned`. The tracker never determines ownership. Factory recomputes the result when you read the view.

## Move or remove a space

Factory blocks moves and removal while a process holds a run or a run waits in the queue. Unfinished runs keep a Git worktree linked to the old folder. Finish them before moving or run `git worktree repair` from the new checkout.

Rename the checkout on disk. Update its configured target if it has one. Update DIT if the tracker moved too. This includes a tracker beside the checkout when you rename their parent. Then record each move.

```sh
mv ./shop ./storefront
metaphor-factory space move studio/shop ./storefront
metaphor-factory space show studio/shop
metaphor-factory space rules studio/shop
metaphor-factory space disconnect studio/shop studio/api
metaphor-factory space remove own/notes
metaphor-factory workspace remove own
metaphor-factory audit verify
```

Factory saves one Git root commit when you add a space. It checks that the checkout still has that commit, even on another branch. Clones can have the same commit. This check cannot establish ownership. If the original checkout still has the commit, Factory treats the new folder as a copy. An empty or shallow checkout has no saved commit at registration. Use `--same-project` to confirm a move in that case. Factory cannot recognize such a checkout after a rename if you run it under another target. Record the move before you run it, or its history starts again from zero. A missing folder or a different repository there blocks the run. Register a new project occupying the former path as its own space so it starts with a fresh identity.

Moving preserves the space name, project history, solutions, instruction confirmations and connections. Update any absolute paths in the operator sharing group to authorize the new location. Before removing a space, disconnect every space that borrows its sign-in. Removal deletes the registration and its remaining connections. The checkout becomes unregistered and uses the machine sign-in for future runs. Files, sign-in folders, trackers, runs, solutions and protected history remain. Adding an ordinary checkout again at the same path restores its assignment. Removing a moved space requires `--forget-moved-history` because adding its current path again would lose the original identity. Remove every space before removing its workspace.
