<!-- SPDX-FileCopyrightText: 2026 Advanced Micro Devices, Inc. -->
<!-- SPDX-License-Identifier: MIT -->

# Shared database and resource lifecycle design for agentCluster

This note proposes an agentCluster design informed by Hyperloom's resource ownership,
leases, Blackboard writer roles, and integration workflow. The database design below
is a recommendation, not a description of an existing Hyperloom database service.

An agent's lifetime must not determine the lifetime of shared business resources.
Use database transactions for database concurrency; do not reproduce Hyperloom's
file-backed Blackboard inside a database.

## Ownership and cleanup boundaries

| Resource | Owner | Action when an agent ends |
|---|---|---|
| Database instance and shared business records | Cluster or business service | Keep them; agent termination does not authorize deletion |
| Connection, transaction, and active query | Executing process or database service, associated with an agent run | Cancel work, roll back unfinished transactions, and release the connection |
| Task claim or exclusive resource lease | A specific execution with a bounded lease | Revoke or expire ownership before reassignment |
| Temporary records and artifacts | A specific execution | Delete according to ownership and retention policy |
| Committed business results | Business workflow | Retain unless the workflow explicitly requires compensation |

Give every agent launch a new `run_id`. A reusable agent name alone cannot distinguish
an old execution from its replacement.

## Reference patterns in Hyperloom

- [Blackboard](/Users/zhangyifu/GitHub/Hyperloom/src/hyperloom/blackboard/local/blackboard.py) checks writer roles
  for different state families. This informs ownership of task, result, and lease
  updates. Application checks do not replace database permissions.
- [Claims](/Users/zhangyifu/GitHub/Hyperloom/src/hyperloom/blackboard/local/claims.py) use generations and expiry
  to coordinate competing owners. A database implementation should use atomic
  transactions or conditional updates instead of claim files.
- [Branch leases](/Users/zhangyifu/GitHub/Hyperloom/src/hyperloom/toolbox/branch_leases.py) distinguish a request
  to release a GPU from confirmation that the resource is reusable. The same
  distinction matters when cancelling queries and reclaiming connections.
- [Integrator](/Users/zhangyifu/GitHub/Hyperloom/src/hyperloom/scheduling/integrator.py) evaluates candidate
  changes before publishing a shared result. This pattern is useful for conflicting
  business proposals, but unnecessary for independent database writes.

## Database concurrency

One shared database does not require one global writer thread. Independent records
can be updated concurrently. Transitions of the same task or resource require a
transaction, conditional update, or row lock appropriate to the database.

Assign responsibility explicitly: agents submit results, the scheduler owns task
transitions, and the resource manager owns lease transitions. Expose those operations
through narrow interfaces instead of allowing every agent to update every table.

Do not hold a database transaction open while waiting for an LLM response or external
tool. Persist the claim, perform the work, then use a short transaction to validate
ownership and commit the result.

## Leases and stale executions

A lease record can contain:

```text
resource_id
holder_run_id
generation
expires_at
state
```

Acquire, renew, revoke, and reassign leases atomically. Use database time for expiry
decisions. Each new grant increments the generation; renewal requires the matching
holder and generation and must not revive an expired grant.

Result submission must validate the current holder, generation, active state, and
expiry in the same transaction as the protected write. This fencing prevents an old
agent that resumes after a pause from overwriting its successor's work. A check
performed before the transaction is insufficient because ownership can change between
the check and the write.

Fencing only protects operations that enforce it. External services need their own
generation checks or idempotency mechanism; a database lease alone cannot stop an old
process from making external side effects.

## Termination and connection cleanup

For an orderly shutdown:

1. Stop accepting new requests from the execution.
2. Revoke its authority to submit protected writes.
3. Cancel in-flight queries and roll back unfinished transactions.
4. Confirm that each connection is reusable.
5. Return clean connections to their owning pool; discard connections whose state
   cannot be established.
6. Schedule cleanup of execution-owned temporary resources.

A shared database service can centrally associate requests and connections with agent
runs. When agents connect directly, each process owns its connections and pool; those
connections cannot be returned to a different process's in-memory pool. Server-side
timeouts and connection termination may be needed for lost clients, depending on the
database and deployment.

Normal shutdown can use `finally` to accelerate cleanup. Crashes and forced termination
require lease expiry and an independent reclamation worker.

```text
Agent -- acquire / renew --> Resource Manager -- transaction --> Database
  |                                                               ^
  +-- submit result with run_id and generation --------------------+

Normal exit ------> explicit release
Crash or silence -> lease expiry -> idempotent reclamation
```

## Safe reclamation

Cleanup must be repeatable and scoped to the exact execution and generation. A delayed
cleanup job must not delete resources belonging to a new holder. For external resources,
prefer identifiers unique to each execution, or deletion operations that condition on
the owner; a database ownership check followed by an unconditional external deletion
can still race reassignment.

Persist cleanup progress so another worker can retry after failure. Separate logical
revocation from physical cleanup: reject stale writes immediately, but do not advertise
an exclusive physical resource as reusable until its release is confirmed.

Preserve committed business results. Roll back unfinished transactions. Delete temporary
data only under an explicit retention policy. Agent destruction is not a general rollback
of everything that agent has ever written.

## Publishing a shared result

When several agents propose changes to the same business artifact, keep candidate
results separate until validation and conflict resolution finish:

```text
Agent A / B / C -> separate candidates -> validation -> transactional publication
```

The publishing component should verify that the base version is still current before
updating the official result. If it changed, re-evaluate the candidate against the new
version. Independent writes need no such integration layer.

## Deployment choices still required

The database engine (for example PostgreSQL, MySQL, or SQLite) and execution model
(processes, containers, or asynchronous tasks in one process) determine transaction
syntax, connection pooling, cancellation, and reclamation details. Resolve these before
implementing the design; the ownership and lifecycle rules above apply across them.
