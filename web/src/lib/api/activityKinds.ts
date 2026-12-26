/** Activities that only read from a host. Pages start them to show something, and they change nothing. */
const LOOKUPS: ReadonlySet<string> = new Set(["file_list", "file_read", "backup_read", "log_fetch", "port_status"]);

/** Whether an activity of `kind` changes nothing, so nobody has to be told and nothing has to be fetched again. */
export function isLookup(kind: string): boolean {
	return LOOKUPS.has(kind);
}
