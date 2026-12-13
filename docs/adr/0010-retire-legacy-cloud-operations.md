# Require migration before using a legacy cloud library

Legacy cloud libraries support only the inspection and access needed to migrate into the current format. Ordinary cloud operations, including connection write probes, cannot modify or consume the legacy library. Existing migration and join flows provide the upgrade path; local backup and restore remain available.

Migration preserves remote history. A remote-only Game stays unmanaged on this Device until the player adds it.

Local removal stops management and removes local backups. It preserves live save files and shared history. Refreshing cloud metadata respects the player's choice. Permanent deletion covers the Shared Library and all Devices. Both actions require the player to type `yes`. See [removal semantics](../sync-model.md#removal-semantics) for their effects on Archive copies.
