import { type ReactNode, useEffect, useId, useState } from "react";
import { MdArrowDownward, MdArrowUpward, MdUnfoldMore, MdViewAgenda, MdViewHeadline } from "react-icons/md";
import { Button, EmptyState, ErrorState, Skeleton } from "@/components/ui";
import { cx } from "@/components/ui/cx";
import { useMediaQuery } from "@/features/theme/mediaStore";
import classes from "./DataTable.module.css";
import type { SortDirection } from "./listSearchSchema";

export const CARD_QUERY = "(max-width: 767.98px)";
/** Row count above which the table asks the browser to skip rendering off-screen rows. */
export const VIRTUAL_ROW_THRESHOLD = 200;
const DENSITY_KEY = "gw.table-density";
const SKELETON_ROWS = 6;
const NO_ROWS: unknown[] = [];

export type TableDensity = "compact" | "comfortable";

export interface DataColumn<T> {
	id: string;
	header: string;
	cell: (row: T) => ReactNode;
	/** Sort field sent to the API; makes the header a sort button. */
	sortField?: string;
	align?: "end";
	/** The column shown as the card title below 768px; the first column when none is marked. */
	primary?: boolean;
}

export interface DataTableError {
	message: string;
	requestId?: string;
}

export interface DataTableProps<T> {
	/** Accessible name of the table. */
	label: string;
	columns: DataColumn<T>[];
	rows: T[] | undefined;
	rowKey: (row: T) => string;
	/** True until the first page has arrived. */
	loading?: boolean;
	/** True while a refetch is in flight; the current rows stay visible. */
	fetching?: boolean;
	error?: DataTableError | null;
	onRetry?: () => void;
	sort?: { field: string; dir: SortDirection };
	onSort?: (field: string) => void;
	/** True when a search term or filter is set; an empty page then reads as "no results". */
	filtered?: boolean;
	onClearFilters?: () => void;
	/** Shown when the list has no rows and no filter is set. */
	empty: ReactNode;
	/** Identifies the requested view (search state); a change applies new rows at once instead of holding them. */
	viewKey: string;
	/** Rows in use, such as a running server; in Gamer Mode they get the rainbow ring and name. */
	isActive?: (row: T) => boolean;
}

/** True while the pointer is over, or keyboard focus is inside, `node`. */
function useInteractionHold(node: HTMLElement | null): boolean {
	const [pointerOver, setPointerOver] = useState(false);
	const [focusInside, setFocusInside] = useState(false);
	useEffect(() => {
		if (!node) {
			return;
		}
		const enter = () => setPointerOver(true);
		const leave = () => setPointerOver(false);
		const focus = () => setFocusInside(true);
		const blur = () => setFocusInside(false);
		node.addEventListener("pointerenter", enter);
		node.addEventListener("pointerleave", leave);
		node.addEventListener("focusin", focus);
		node.addEventListener("focusout", blur);
		return () => {
			node.removeEventListener("pointerenter", enter);
			node.removeEventListener("pointerleave", leave);
			node.removeEventListener("focusin", focus);
			node.removeEventListener("focusout", blur);
			setPointerOver(false);
			setFocusInside(false);
		};
	}, [node]);
	return pointerOver || focusInside;
}

/** Marks the active table rows that are in view, so that only those move; cards use `content-visibility` instead. */
function useRowsInView(node: HTMLElement | null, activeKeys: string): void {
	useEffect(() => {
		if (!node || !activeKeys || typeof IntersectionObserver === "undefined") {
			return;
		}
		const observer = new IntersectionObserver((entries) => {
			for (const entry of entries) {
				entry.target.toggleAttribute("data-onscreen", entry.isIntersecting);
			}
		});
		for (const row of node.querySelectorAll("tr[data-active]")) {
			observer.observe(row);
		}
		return () => observer.disconnect();
	}, [node, activeKeys]);
}

function readDensity(): TableDensity {
	try {
		return localStorage.getItem(DENSITY_KEY) === "comfortable" ? "comfortable" : "compact";
	} catch {
		return "compact";
	}
}

/** Rows of `next` that are new or whose data differs from `previous`, plus rows that disappeared. */
export function countUpdates<T>(previous: T[], next: T[], rowKey: (row: T) => string): number {
	const before = new Map(previous.map((row) => [rowKey(row), row]));
	let changed = 0;
	for (const row of next) {
		if (before.get(rowKey(row)) !== row) {
			changed += 1;
		}
		before.delete(rowKey(row));
	}
	return changed + before.size;
}

export function DataTable<T>({
	label,
	columns,
	rows,
	rowKey,
	loading = false,
	fetching = false,
	error,
	onRetry,
	sort,
	onSort,
	filtered = false,
	onClearFilters,
	empty,
	viewKey,
	isActive,
}: DataTableProps<T>) {
	const cards = useMediaQuery(CARD_QUERY);
	const [density, setDensity] = useState<TableDensity>(readDensity);
	const [body, setBody] = useState<HTMLDivElement | null>(null);
	const holding = useInteractionHold(body);
	const captionId = useId();

	// Rows are held while the pointer or focus is inside, so live updates never move a row under the cursor
	const incoming = rows ?? (NO_ROWS as T[]);
	const [shown, setShown] = useState({ rows: incoming, viewKey });
	if (shown.viewKey !== viewKey || (!holding && shown.rows !== incoming)) {
		setShown({ rows: incoming, viewKey });
	}
	const visible = shown.rows;
	const updates = holding && shown.rows !== incoming ? countUpdates(shown.rows, incoming, rowKey) : 0;
	const activeKeys = new Set(isActive ? visible.filter(isActive).map(rowKey) : []);
	// The layout is part of the key: switching between cards and table mounts new rows
	useRowsInView(body, cards || loading ? "" : [...activeKeys].join(" "));

	function chooseDensity(next: TableDensity) {
		setDensity(next);
		try {
			localStorage.setItem(DENSITY_KEY, next);
		} catch {
			// The choice then lasts for this visit only
		}
	}

	if (error && !rows) {
		return (
			<ErrorState
				message={error.message}
				retryPending={fetching}
				{...(error.requestId ? { requestId: error.requestId } : {})}
				{...(onRetry ? { onRetry } : {})}
			/>
		);
	}

	if (!loading && visible.length === 0) {
		return filtered ? (
			<EmptyState
				title="No results"
				description="Nothing matches the current search and filters."
				action={
					onClearFilters ? (
						<Button intent="neutral" onClick={onClearFilters}>
							Clear filters
						</Button>
					) : undefined
				}
			/>
		) : (
			empty
		);
	}

	const primary = columns.find((column) => column.primary) ?? columns[0];
	const content = (column: DataColumn<T>, row: T): ReactNode =>
		column === primary ? <span className={activeKeys.has(rowKey(row)) ? "rainbow-text" : undefined}>{column.cell(row)}</span> : column.cell(row);

	return (
		<div className={cx(classes.root, cards ? undefined : classes.framed)} data-density={density} aria-busy={loading || fetching}>
			{error ? (
				<p role="alert" className={classes.stale}>
					{error.message} - showing the last loaded data.
				</p>
			) : null}
			<div className={classes.head}>
				<div className={classes.toolbar}>
					<div role="status" className={classes.live}>
						{updates > 0 ? (
							<button type="button" className={classes.pill} onClick={() => setShown({ rows: incoming, viewKey })}>
								{updates} updated - show
							</button>
						) : null}
					</div>
					{cards ? null : (
						<fieldset className={classes.density}>
							<legend className={classes.srOnly}>Row density</legend>
							<button
								type="button"
								className={classes.densityButton}
								aria-pressed={density === "compact"}
								onClick={() => chooseDensity("compact")}
							>
								<MdViewHeadline aria-hidden="true" />
								<span className={classes.srOnly}>Compact rows</span>
							</button>
							<button
								type="button"
								className={classes.densityButton}
								aria-pressed={density === "comfortable"}
								onClick={() => chooseDensity("comfortable")}
							>
								<MdViewAgenda aria-hidden="true" />
								<span className={classes.srOnly}>Comfortable rows</span>
							</button>
						</fieldset>
					)}
				</div>
				<div className={classes.body} ref={setBody}>
					{cards ? (
						<ul className={classes.cards} aria-label={label}>
							{loading
								? skeletonRows().map((key) => (
										<li key={key} className={classes.card}>
											<Skeleton />
											<Skeleton />
										</li>
									))
								: visible.map((row) => (
										<li
											key={rowKey(row)}
											className={activeKeys.has(rowKey(row)) ? "border-rainbow-glow" : undefined}
											data-running={activeKeys.has(rowKey(row)) || undefined}
										>
											{/* The ring lies behind this box, so the item around it has no background of its own */}
											<div className={classes.card}>
												<div className={classes.cardTitle}>{primary ? content(primary, row) : null}</div>
												<dl className={classes.cardFields}>
													{columns
														.filter((column) => column !== primary)
														.map((column) => (
															<div key={column.id} className={classes.cardField}>
																<dt>{column.header}</dt>
																<dd>{column.cell(row)}</dd>
															</div>
														))}
												</dl>
											</div>
										</li>
									))}
						</ul>
					) : (
						<div className={classes.scroll}>
							<table className={cx(classes.table, visible.length > VIRTUAL_ROW_THRESHOLD && classes.virtual)} aria-labelledby={captionId}>
								<caption id={captionId} className={classes.srOnly}>
									{label}
								</caption>
								<thead>
									<tr>
										{columns.map((column) => (
											<th
												key={column.id}
												scope="col"
												className={cx(column.align === "end" && classes.end)}
												aria-sort={column.sortField ? sortState(sort, column.sortField) : undefined}
											>
												{column.sortField && onSort ? (
													<button type="button" className={classes.sortButton} onClick={() => onSort(column.sortField as string)}>
														{column.header}
														<SortIcon sort={sort} field={column.sortField} />
													</button>
												) : (
													column.header
												)}
											</th>
										))}
									</tr>
								</thead>
								<tbody>
									{loading
										? skeletonRows().map((key) => (
												<tr key={key}>
													{columns.map((column) => (
														<td key={column.id}>
															<Skeleton />
														</td>
													))}
												</tr>
											))
										: visible.map((row) => (
												<tr key={rowKey(row)} data-active={activeKeys.has(rowKey(row)) || undefined}>
													{columns.map((column) => (
														<td key={column.id} className={cx(column.align === "end" && classes.end)}>
															{content(column, row)}
														</td>
													))}
												</tr>
											))}
								</tbody>
							</table>
						</div>
					)}
				</div>
			</div>
		</div>
	);
}

function skeletonRows(): string[] {
	return Array.from({ length: SKELETON_ROWS }, (_, index) => `skeleton-${index}`);
}

function sortState(sort: DataTableProps<unknown>["sort"], field: string): "ascending" | "descending" | "none" {
	if (sort?.field !== field) {
		return "none";
	}
	return sort.dir === "asc" ? "ascending" : "descending";
}

function SortIcon({ sort, field }: { sort: DataTableProps<unknown>["sort"]; field: string }) {
	if (sort?.field !== field) {
		return <MdUnfoldMore aria-hidden="true" className={classes.sortIdle} />;
	}
	return sort.dir === "asc" ? <MdArrowUpward aria-hidden="true" /> : <MdArrowDownward aria-hidden="true" />;
}
