# Workflows

QAIL Flow Engine is a storage-agnostic workflow state machine for business
flows that pause, resume, branch, notify, charge, and run QAIL AST queries.

QAIL Flow Ledger is the PostgreSQL-backed executor wrapper that stores the
runtime guarantees needed for production: workflow state, leases, operation
idempotency, side-effect replay, and timeout due-row discovery.

## When To Use It

Use workflows for app-level processes where a single HTTP request is too small
to model the real business state:

- WhatsApp booking recovery after an operator declines
- vendor notification and accept/decline loops
- payment charge creation followed by confirmation events
- timeout fallback paths when a user, vendor, or provider never responds
- multi-step inventory or booking reconciliation

Do not use workflows as a replacement for database transactions. Use normal
transactions for one atomic database change. Use workflows when the process
spans external systems and time.

## Definition Model

A workflow definition is a named state machine. Each transition owns a list of
steps:

```rust
use std::time::Duration;
use qail_core::Qail;
use qail_workflow::{ChannelKind, WorkflowDefinition, WorkflowStep};

let definition = WorkflowDefinition::new("booking_recovery")
    .version("2026-06")
    .initial_state("operator_declined")
    .transition("operator_declined", "waiting_for_vendor", vec![
        WorkflowStep::query(
            &Qail::get("vendor_slots")
                .columns(["id", "phone", "price"])
                .eq("status", "available")
                .limit(10),
            Some("alternatives"),
        ),
        WorkflowStep::for_each("alternatives", vec![
            WorkflowStep::notify(
                ChannelKind::WhatsApp,
                "booking_opportunity",
                "item.phone",
            ),
        ]),
        WorkflowStep::wait_or(
            "vendor.accepted",
            Duration::from_secs(900),
            vec![WorkflowStep::transition("timed_out")],
        ),
    ]);
```

`WorkflowStep::query` persists QAIL wire text produced by
`qail_core::wire::encode_cmd_text`; it is not a raw SQL payload. Commands whose
canonical text does not reparse exactly are persisted as `QAIL-CMD/2` AST JSON,
so the step executes the command it was built from.

## Runtime Operations

The public runtime entry points are:

| Operation | Use |
|-----------|-----|
| `run_workflow` | Execute from the current state until completion or wait |
| `resume_workflow_with_event` | Resume a paused workflow with a named external event |
| `timeout_workflow` | Execute the `on_timeout` fallback for the current wait |
| `timeout_due_workflows` | Drain due workflow ids from the executor and timeout each one |

Use `WorkflowRunOptions` in production:

```rust
use std::time::Duration;
use qail_workflow::WorkflowRunOptions;

let options = WorkflowRunOptions::default()
    .with_lease("worker-a", Duration::from_secs(30))
    .with_idempotency_key("webhook:vendor.accepted:event-123");
```

A lease prevents concurrent workers from executing the same workflow id at the
same time. An idempotency key prevents the same external event, scheduler tick,
or retry from running the workflow operation twice.

## Executor Contract

`qail-workflow` is generic. Your application implements `WorkflowExecutor` for
business-side effects:

- execute a QAIL query payload
- send a notification
- create a payment charge
- save/load workflow state
- optionally acquire/release leases
- optionally record operation idempotency
- optionally record side-effect results
- optionally find due timeout rows

The default trait methods are permissive so tests and in-memory experiments are
easy. Production executors should implement the runtime hooks. Otherwise, the
engine can pause/resume, but it cannot prove distributed lease ownership,
idempotent resume, or durable side-effect replay.

## Flow Ledger For PostgreSQL

