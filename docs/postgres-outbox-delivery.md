# PostgreSQL Outbox Delivery Contract

The outbox is intended to deliver Elasticsearch projection events with
at-least-once semantics. A projection worker must use a stable Elasticsearch
document ID and tolerate replay: a worker can write successfully and crash
before acknowledging the outbox event.

Migration `0010_outbox_delivery_leases.sql` adds a bounded retry budget and
dead-letter timestamp. Pending events are eligible when available and their
lease is absent or expired. A consumer must acknowledge only after the
Elasticsearch write is confirmed. Transient failures should release the lease
and schedule exponential backoff. Events that exhaust their retry budget
require operator inspection and an explicit replay decision.

The migration does not start a worker, define aggregate payload schemas, or
switch any application write path to PostgreSQL. Domain changes must write
the outbox row in the same PostgreSQL transaction as their source-of-truth
mutation before projection delivery can be considered reliable.
