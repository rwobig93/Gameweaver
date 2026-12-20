import { useInfiniteQuery, useMutation } from "@tanstack/react-query";
import { useNavigate } from "@tanstack/react-router";
import { type FormEvent, useState } from "react";
import { Button, TextField, useToast } from "@/components/ui";
import { describeError } from "@/lib/api/describeError";
import { queryKeys } from "@/lib/api/keys";
import { downloadText } from "@/lib/download";
import { ActionError } from "../ActionError";
import classes from "../Admin.module.css";
import { type AuditEvent, type AuditFilters, auditApi } from "./api";
import { auditCsv } from "./csv";
import { EventDetail } from "./EventDetail";
import { EventTable } from "./EventTable";
import { type AuditSearch, cleanSearch, FILTER_KEYS } from "./search";

/** Most rows one CSV export fetches. */
export const EXPORT_LIMIT = 5000;

function filtersOf(search: AuditSearch): AuditFilters {
	return Object.fromEntries(FILTER_KEYS.map((key) => [key, search[key]]));
}

const FIELDS: { key: (typeof FILTER_KEYS)[number]; label: string; type?: string }[] = [
	{ key: "actor", label: "Actor" },
	{ key: "action", label: "Action" },
	{ key: "target_type", label: "Target type" },
	{ key: "target_id", label: "Target id" },
	{ key: "request_id", label: "Request id" },
	{ key: "from", label: "From", type: "date" },
	{ key: "to", label: "To", type: "date" },
];

/** The audit trail with URL-shareable filters, a detail view per event and a CSV export of the filtered result. */
export function AuditPage({ search }: { search: AuditSearch }) {
	const navigate = useNavigate();
	const { toast } = useToast();
	const filters = filtersOf(search);
	const [draft, setDraft] = useState<Record<string, string>>(() => Object.fromEntries(FILTER_KEYS.map((key) => [key, search[key] ?? ""])));
	const query = useInfiniteQuery({
		queryKey: [...queryKeys.admin.audit(), filters],
		queryFn: ({ pageParam }) => auditApi.page(filters, pageParam, 50),
		initialPageParam: undefined as string | undefined,
		getNextPageParam: (page) => page.next_cursor ?? undefined,
		retry: false,
	});
	const events = query.data?.pages.flatMap((page) => page.items);
	const open = events?.find((event) => event.id === search.event) ?? null;
	const filtered = FILTER_KEYS.some((key) => search[key] !== undefined);

	const apply = (next: Record<string, string | undefined>): void => {
		void navigate({ to: "/admin/audit", search: cleanSearch(next) as never });
	};
	const submit = (event: FormEvent): void => {
		event.preventDefault();
		apply(draft);
	};
	const clear = (): void => {
		setDraft(Object.fromEntries(FILTER_KEYS.map((key) => [key, ""])));
		apply({});
	};
	const exportCsv = useMutation({
		mutationFn: () => auditApi.all(filters, EXPORT_LIMIT),
		onSuccess: ({ events: rows, truncated }) => {
			downloadText("audit-events.csv", auditCsv(rows), "text/csv;charset=utf-8");
			toast({
				title: "Export ready",
				description: truncated
					? `The file holds the newest ${EXPORT_LIMIT} events; narrow the filters for the rest.`
					: `${rows.length} events exported.`,
				tone: truncated ? "warning" : "success",
			});
		},
	});
	const select = (event: AuditEvent | null): void => apply({ ...search, event: event?.id });

	return (
		<div className={classes.page}>
			<div className={classes.row}>
				<h1>Audit</h1>
				<Button pending={exportCsv.isPending} onClick={() => exportCsv.mutate()}>
					Export CSV
				</Button>
			</div>
			<form onSubmit={submit} className={classes.section} aria-label="Audit filters">
				<div className={classes.filters}>
					{FIELDS.map((field) => (
						<TextField
							key={field.key}
							label={field.label}
							type={field.type ?? "text"}
							value={draft[field.key] ?? ""}
							maxLength={128}
							onChange={(event) => setDraft((current) => ({ ...current, [field.key]: event.target.value }))}
						/>
					))}
					<label className={classes.check}>
						<span>Outcome</span>
						<select value={draft.outcome ?? ""} onChange={(event) => setDraft((current) => ({ ...current, outcome: event.target.value }))}>
							<option value="">Any</option>
							<option value="success">Success</option>
							<option value="denied">Denied</option>
							<option value="error">Error</option>
						</select>
					</label>
				</div>
				<div className={classes.actions}>
					<Button type="submit" variant="filled">
						Apply filters
					</Button>
					<Button onClick={clear}>Clear</Button>
				</div>
			</form>
			<ActionError error={exportCsv.error} />
			<EventTable
				events={events}
				loading={query.isPending}
				error={query.isError ? describeError(query.error) : null}
				onRetry={() => void query.refetch()}
				onOpen={select}
				viewKey={JSON.stringify(filters)}
				filtered={filtered}
				onClearFilters={clear}
			/>
			{query.hasNextPage ? (
				<Button pending={query.isFetchingNextPage} onClick={() => void query.fetchNextPage()}>
					Load older events
				</Button>
			) : null}
			<EventDetail event={open} onClose={() => select(null)} />
		</div>
	);
}
