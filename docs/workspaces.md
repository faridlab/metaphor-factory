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
```

Detection reads the canonical Git root, existing targets, nearby `metaphor.yaml` files and the DIT workspace list. It proposes the folder name and, when neighboring spaces point to just one workspace, that workspace. A tracker at the checkout wins. Otherwise a single tracker in the same Metaphor folder is selected. Check `missing`, `problems` and the choices before adding. Detection and listing leave an absent state directory or an older database alone.

Supply `--name` for a different space name. Use letters, digits, dots, underscores and hyphens, start with a letter or digit and keep names within 48 bytes. Use `--tracker NAME` to select an existing tracker or `--no-tracker` to leave it unbound. If the folder holds a manifest listing other projects, add a listed checkout or explicitly select the enclosing folder with `--project .`. Clone missing projects first.

Factory links a unique configured target when possible. A configured workspace already linked to another client stays with that client. For a new target Factory records a definition with the registry workspace and space names. It uses the manifest project name internally or selects the Git root directly. The environment defaults to `local`. Choose a different one with `--environment`. Every registry change accepts `--operator NAME` and is recorded in [protected history](protected-history.md).

## Connect projects and run a task

```sh
metaphor-factory space connect studio/shop studio/api --reason "Shop calls the catalog API"
metaphor-factory workspace show studio
metaphor-factory space connect studio/shop studio/api --reason "Shop calls the catalog API" --share-memory
```

The first space uses the second. Repeating the command replaces both the reason and sharing permission. A link can only join spaces in one workspace. Review the [solution sharing settings](solutions.md) before allowing memory in either direction.

Select a project for each run using the target shown by Factory. With both workspaces populated, first configure an [isolated worker](continuation.md#isolated-workers) and use a compatible policy. The example assumes the registration returned run ID 1.

```sh
metaphor-factory run register --tracker product --issue 1
metaphor-factory run execute 1 --workspace studio --project shop --environment local \
  --base "$(git -C ./shop rev-parse HEAD)" --task task.md --policy policy.json
```

A new enqueue must pass the same checks. An existing queue entry held as `isolation_required` remains eligible for the next worker pass. Correct the worker configuration or sandbox permissions and repeat `metaphor-factory queue work`. A watching worker checks registrations on each selection. Restart it to reload changed configuration. Changed approved inputs still require the usual queue input checks.

## What is separated and what is not

- **Code.** Factory rejects nested checkouts and shared Git storage across workspaces. Once two workspaces contain spaces, registered runs require an unattended worker. Gates run offline with only the worktree mounted. Before dispatch, Factory tests the Codex implementer's permission profile, including a private read probe against Git HEAD in every other existing registered checkout. This checks specific files on this machine. Factory refuses Codex review, planning and report roles, unverified generic command isolation, host tool servers and decision sources overlapping another workspace. Claude limits file tools through its own `--restricted` option. Factory checks availability of the option and relies on Claude to enforce it.
- **Host programs.** With just one populated workspace, ordinary local runs can still read host files. Codex workspace write restrictions alone allow reads elsewhere. Operator-started previews, release checks, weekly checks and change set tests execute reviewed code on the host. An unregistered project has no workspace boundary. Register all projects that need protection and keep operator files and task inputs trusted.
- **Memory.** Cross-project solution suggestions require both the existing operator permissions and an explicit memory connection if either checkout is registered. Disconnecting revokes that connection for future dispatches. A connection grants no filesystem access.
- **Sign-ins.** One provider account is shared by all entries using that adapter on the machine. Workspaces and spaces cannot isolate sign-ins. Use separate operator environments if account separation is essential.
- **Trackers.** A bound tracker must match both its name and canonical folder. An unbound space cannot use another workspace's tracker. The selected issue text can enter the prompt. Keep unrelated clients out of the tracker.
- **Rules.** A SPACE DOES NOT INHERIT RULES FROM ITS WORKSPACE YET. Each space uses the rules of its own checkout and policy.
- **Cost.** Attempts and project limits follow the checkout identity. Provider accounts and account pauses remain shared. This view has no workspace spending totals or workspace limits.

## How older runs are counted

The overview counts active work only while a process holds a run or attempt lease. Waiting decisions use the same evidence as the queue. Each workspace sums its spaces. Unknown counts appear as `null`.

Factory compares the target in the queue request or direct run record with the checkout identities on attempts. With no attempt identities it uses the target if registered. Otherwise every identity must agree on one space, and a registered target must agree with it. Missing or contradictory evidence goes to `unassigned`. The tracker never determines ownership. Factory recomputes the result when you read the view.

## Move or remove a space

Finish running work and resolve undispatched queue entries first. Rename the checkout on disk, update any configured target and any tracker inside the moved folder, then record the move.

```sh
mv ./shop ./storefront
metaphor-factory space move studio/shop ./storefront
metaphor-factory space show studio/shop
metaphor-factory space disconnect studio/shop studio/api
metaphor-factory space remove own/notes
metaphor-factory workspace remove own
metaphor-factory audit verify
```

Factory compares the sorted root commits of the Git histories. Two clones can have the same roots, so this check cannot establish ownership. A surviving original checkout makes the new folder a copy. Empty or shallow histories require explicit confirmation with `--same-project`. A missing folder or a different repository there blocks the run. Register a new project occupying the former path as its own space so it starts with a fresh identity.

Moving preserves the space name, project history, solutions, instruction confirmations and connections. Update any absolute paths in the operator sharing group to authorize the new location. Removal deletes the registration and its connections. Files, trackers, runs, solutions and protected history remain. Adding an ordinary checkout again at the same path restores its assignment. Removing a moved space requires `--forget-moved-history` because adding its current path again would lose the original identity. Remove every space before removing its workspace.
