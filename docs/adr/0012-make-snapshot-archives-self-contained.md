# Make Snapshot Archives self-contained

Each Snapshot Archive contains the original save data grouped by readable Save Unit names, identification and location metadata, and recovery instructions. Duplicating this information lets a player recover a backup without Game Save Manager or its catalog.

The filename combines the capture time with a random suffix. Snapshot identity and ancestry are independent of the filename. Transfers preserve the original name and metadata, including unknown capture times.

Local and cloud copies use the same representation. Device positions and deletion records belong to synchronization metadata. An Archive alone cannot establish either. [Local format migration](0013-scope-format-upgrades-to-local-migration.md) leaves existing cloud copies untouched.
