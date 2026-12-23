---
myst:
    html_meta:
        "description": "Architecture patterns for safe multi-agent collaboration in Hyperloom."
        "keywords": "Hyperloom, multi-agent, worktree, sandbox, lease, Blackboard, Integrator, concurrency"
---
# Multi-agent collaboration architecture

Hyperloom uses a controlled collaboration model for autonomous agents. Agents can work
in parallel, but they do not directly share mutable workspaces, GPU ownership, or
authority over session state. The architecture separates proposal, measurement,
judgement, and integration.

```text
specialist A ── worktree A ── sandbox A ─┐
specialist B ── worktree B ── sandbox B ─┼─> Toolbox measurements
specialist C ── worktree C ── sandbox C ─┘             │
                                                      v
                                               Rule Gate judgement
                                                      │
                                                      v
                                             Integrator / integration branch
                                                      │
                                                      v
                                             reports and knowledge bases
```

## Isolation boundaries

Each specialist receives its own worktree and sandbox. Source edits, temporary files,
build products, and agent processes therefore do not share the same mutable directory.
The sandbox wrapper owns process confinement; a local GPU lease owns the cards and the
agent's working directory.

Isolation is intentionally stronger than an in-process lock. A crashed or blocked agent
cannot corrupt another agent's worktree, and its uncommitted changes do not become part
of the integration branch.

## Resource ownership

The Toolbox is the owner of measurement capacity. A `BranchLeases` instance protects its
lease tables with a `threading.Lock` and treats a card as unavailable from the moment it
is promised. A lease is returned only after the holder's processes stop and the driver
shows that the card's memory has drained. Cards that still contain resident memory stay
out of the pool and are rechecked later.

The measurement queue and running jobs are coordinated on the Toolbox event loop with
`asyncio.Lock` and task lifecycle tracking. A lease can therefore not race a test into
using the same card, even when requests arrive from different tasks or threads.

## Blackboard as a concurrency boundary

The Blackboard is a directory-backed coordination store. It is not a shared dictionary
that every agent may mutate. Each state family has one owning writer:

| State | Owner |
|---|---|
| Branch start/stop and scheduling decisions | Scheduler |
| Test requests, results, and withdrawals | Toolbox |
| Specialist branch judgements | Rule Gate |
| Integration judgements and merge attempts | Integrator |
| Branch claims, logs, and learnings | The specialist runtime for that branch |

Writes validate the writer role. An agent cannot silently overwrite state owned by
another component.

## Claims and duplicate work

Before a specialist measures a candidate, it claims the candidate's identity, usually
the parent commit plus the optimization intent. Claims are generation files:

```text
claims/<token>.000001.json
claims/<token>.000002.json
```

Only one process can publish a particular generation. A competing writer rereads the
new generation and either observes the live holder or retries after expiry. Claim state
is derived from the claim expiry and the test record, so a crashed specialist does not
hold a candidate forever.

## Measurement and judgement

Agents propose changes; they do not decide whether those changes land. The Toolbox
measures a candidate in a fresh sandbox. The Rule Gate compares it with the relevant
parent or integration head, checks the accuracy/correctness guard, and records whether
the candidate improved, regressed, or failed to measure.

This keeps performance evidence separate from agent preference. A specialist may keep
working after submitting a candidate, but only the recorded measurement and gate result
can advance it.

## Integrator as the single integration writer

`src/hyperloom/scheduling/integrator.py` contains the `Integrator`. It is a scheduler
component, not another specialist agent. Its main entry point is
`Integrator.integrate_next()`.

For each round it:

1. Reads committed specialist candidates from the Blackboard.
2. Selects up to the integration branch's `K` candidates.
3. Constructs each merge against the current integration head.
4. Resolves patch conflicts directly or asks `LlmPatchResolver` for a rewrite.
5. Runs an integration measurement through the Toolbox.
6. Waits for Rule Gate judgement and the regression set.
7. Lands at most one candidate on the integration branch.
8. Records the merge attempt, overridden values, source commits, and outcome.

The merge order prioritizes a stranded lead adoption, then a foundation fix, then the
candidate with the largest measured gain on the current integration head. Candidates
that were tested on an older head are retried on the new head rather than blindly
stacked.

The repository contract makes `integration` a special branch: only the Integrator may
advance it through `commit_integration()`. This prevents a specialist, Rule Gate, or
ordinary scheduler path from changing the shared result behind the Integrator's back.

## Filesystem and cross-process safety

For shared persistent stores, Hyperloom uses atomic publication and file locks rather
than relying on Python object locks. Files are written completely and published by
rename; Recipe KB identity directories use an exclusive `fcntl` lock while being
updated. This protects coordination when multiple processes or hosts use the same
shared directory.

## Failure model

The design assumes agents and external tools can crash. It responds by making ownership
and recovery explicit:

- expired claims can be reacquired;
- unfinished tests remain represented in the Blackboard and can be recovered or
  withdrawn;
- leased GPUs are drained before reuse;
- unresolved patch conflicts are recorded and skipped;
- a failed Toolbox task makes later callers observe the Toolbox failure instead of
  silently continuing with incomplete state;
- only tested, gate-approved, regression-clean candidates reach the integration branch.

The result is not general thread safety for third-party inference frameworks or kernel
code. Hyperloom protects its own coordination layer by isolating those components in
separate processes and sandboxes, serializing ownership of scarce resources, and making
all cross-agent decisions explicit in the Blackboard.

## Source map(root dir is '/Users/zhangyifu/GitHub/Hyperloom')

- Session model: `docs/conceptual/optimization-loop.md`
- Integrator: `src/hyperloom/scheduling/integrator.py`
- Blackboard writer and claim storage: `src/hyperloom/blackboard/local/blackboard.py` and `src/hyperloom/blackboard/local/claims.py`
- GPU leases: `src/hyperloom/toolbox/branch_leases.py`
- Toolbox task lifecycle: `src/hyperloom/toolbox/toolbox.py`
- Integration branch contract: `src/hyperloom/contracts/repo.py`
