-- Whether the server of an activity was private, written when the server is removed. NULL while
-- the server exists, and for the activities of servers that were removed before this column:
-- nobody knows about those, so they count as private.
ALTER TABLE commands ADD COLUMN server_private BOOLEAN;
