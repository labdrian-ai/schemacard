# Product

## What and for whom

schemacard is for teams whose AI agents (and people) need to understand the organization's databases without being handed credentials or free SQL access.
It connects read-only to each registered database, records its structure, keeps the meaning people and agents add (descriptions, glossary, notes, sample queries), and serves that catalog through MCP tools.

## Limits that hold across works

- Agents never run SQL against a source database through schemacard, and no tool returns a connection string ([schemacard-v0-1-4](works/schemacard-v0-1/decisions.md)).
- Agent writes are limited to catalog metadata; a description an agent proposes becomes the description only after a person approves it ([schemacard-v0-1-5](works/schemacard-v0-1/decisions.md)).
- Connection strings are encrypted at rest, with the key in a separate file outside the store ([schemacard-v0-1-3](works/schemacard-v0-1/decisions.md)).
- Re-syncing keeps meaning attached to objects that still exist and flags dropped ones instead of deleting them ([schemacard-v0-1-6](works/schemacard-v0-1/decisions.md)).
- Sample data in code, docs and tests is generic and fictional (an "acme shop" with customers, orders and products) ([schemacard-v0-1-9](works/schemacard-v0-1/decisions.md)).
