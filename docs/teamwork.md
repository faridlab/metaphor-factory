# Team handovers

Team handovers are off by default. Use them when you want an explicit account of what the implementer checked and how reviewers resolved conflicting reports. Before changing the default, [compare both flows](benchmark.md#compare-team-handovers) on the same tasks. Extra calls have a cost and the scripted examples cannot establish a quality improvement.

Add these sections to an implementation policy.

```json
{
  "review": {"require_criteria": true},
  "parallel": {"max": 2, "reviewers": ["quality", "security"]},
  "remediation": {"settle_calls": 2},
  "team": {"handover_returns": 1, "topics": {"security": "security"}}
}
```

The smallest setting is `"team": {}` with `review.require_criteria` enabled. The issue needs acceptance criteria. Report workflows cannot use this option. Each key in `topics` is a finding category and its value must name a reviewer in `parallel.reviewers`. A name gives a review a focus. Several names backed by one provider do not give full independence.

## Cost and limits

`handover_returns` allows zero to two additional implementation calls across the **whole run**. The default is one. A return continues the same edits before commit, gates and review. It uses the same permissions and provider limits as a scope correction. Only the owner can repeat the provider call for a return by restarting the run. Factory never retries it automatically. A restart preserves the number of returns already used.

The critic and any follow-up share the existing `remediation.settle_calls` allowance of zero to three per run. The example allows one extra implementation call and up to two judgments already included in the review budget. For a single review of one patch with the two named reviewers and no retries or repairs, that means at most six calls in total. Adding `team` to that same policy increases its ceiling by one. Optional review text is dropped when it would exceed the prompt budget. It never creates another file group.

## What Factory can check

The tester is Factory itself. It runs programs and compares facts. No model acts as tester. The implementer adds a `handover` object to the usual JSON report. This example shortens the IDs for readability.

```json
{
  "handover": {
    "covered": [
      {"criterion": "ac-1", "gate": "examples"},
      {"criterion": "ac-2", "test": "tests/empty.rs"}
    ],
    "not_tested": [
      {"criterion": "ac-3", "reason": "The device is unavailable."}
    ]
  }
}
```

Use each supplied ID exactly once. Name one visible policy gate or one regular file in the prospective commit. Use a relative path without links or parent traversal. A stated gap is complete. In a review repair, also supply `fixed` as a list of finding IDs and `not_fixed` as rows with `finding` and `reason`. Account for every blocker sent for repair. Each promised fix is checked against the next complete review.

If anything is missing, Factory returns the report while budget remains. After that it marks missing coverage as “not stated”. Existing report requirements, secret checks and scope restrictions still apply. The tester tells the reviewer which gates passed on the exact tested revision and which did not run. A claim without a passing receipt becomes “not tested”. A file can be named without having run. A passing check alone cannot establish that it exercises the intended behavior. The reviewer must still provide proof for every criterion. An unproven requirement blocks approval.

If the implementer left a gap and the reviewer cannot confirm the requirement, the reviewer sends an objection to the implementer when a repair follows. Only when no repair follows does the reviewer ask the owner whether to require proof or change the requirement. The question quotes the requirement.

## How a disagreement ends

A conflict needs explicit reports. Silence counts as no opinion. Factory compares resolutions and whether reported severities cross the blocking threshold. It also records a critic's objection when the critic disputes a finding or asks for an owner decision.

1. Factory checks a critic's citations against visible code in the tested Git revision. Verified evidence can clear an eligible small finding.
2. If those citations fail and a call remains, Factory asks the assigned reviewer, falling back to the first named reporter and then the ordinary reviewer. One call covers all such findings in the round. A dismissal still requires checked citations. A confirmed problem stays open for repair.
3. If the assigned reviewer gives an invalid answer or cannot back a dismissal with verified evidence, the finding stays open. When a repair follows, the stricter assessment stands and the implementer gets the finding. Otherwise the owner is asked whether to require a change or accept the risk. The finding remains eligible for repair.
4. Only an explicit `owner_choice` from the critic or assigned reviewer sets a finding aside for the owner. Factory keeps the agent's explanation. The question quotes both the reported consequence and the explanation of the choice.

With no budget or an ineligible finding, the stricter assessment stands. Sensitive findings cannot be dismissed through this process, even with a topic assignment.

## Read a conversation

```sh
metaphor-factory agent duties
metaphor-factory run messages RUN
metaphor-factory run messages RUN --json
```

Use `run messages RUN` to read the conversation yourself and `run messages RUN --json` to pass it to a program.

Each row identifies the sender, receiver, kind, topic, reason and evidence. Follow `reply_to` back to an earlier `id`. A settlement uses `evidence`, `topic_owner`, `strictest` or `owner`. Owner questions, answers and finding decisions come from their original records. Treat the local transcript as private. The audit and console show counts without message text. Messages grant no permissions, change no limits and cannot approve a run.
