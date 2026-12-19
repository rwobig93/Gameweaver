import { useMutation } from "@tanstack/react-query";
import { type ReactNode, useState } from "react";
import { Badge, Button, Dialog, DialogClose, ErrorState, Field } from "@/components/ui";
import { describeError } from "@/lib/api/describeError";
import { type PortableReport, profilesApi } from "./api";
import classes from "./shared.module.css";

export interface ImportExportDialogProps {
	trigger: ReactNode;
	/** Name of what is imported, for the title and hints. */
	subject: "profile" | "game" | "profile or game";
	/** Called once the import was applied. */
	onImported?: (report: PortableReport) => void;
}

function EntryList({ title, entries }: { title: string; entries: { slug: string; name: string; changed: string[]; warnings: string[] }[] }) {
	if (entries.length === 0) {
		return null;
	}
	return (
		<section>
			<h3>
				{title} ({entries.length})
			</h3>
			<ul className={classes.errors}>
				{entries.map((entry) => (
					<li key={entry.slug}>
						{entry.name} ({entry.slug}){entry.changed.length ? `: changes ${entry.changed.join(", ")}` : ""}
						{entry.warnings.map((warning) => (
							<div key={warning} className={classes.muted}>
								{warning}
							</div>
						))}
					</li>
				))}
			</ul>
		</section>
	);
}

/** What an import would do, as the dry run reports it. */
export function ImportReportView({ result }: { result: PortableReport }) {
	const { report } = result;
	return (
		<section className={classes.stack} aria-label="Import report">
			<p>
				<Badge tone={result.dry_run ? "info" : "success"}>{result.dry_run ? "Preview, nothing written" : "Imported"}</Badge> Document kind:{" "}
				{result.kind}
			</p>
			{result.review_required ? (
				<p role="note">The imported definitions come from an original export and need a review before servers use them.</p>
			) : null}
			{result.shared_profile ? (
				<p>
					Shared profile {result.shared_profile.name} for {result.shared_profile.game_slug}
				</p>
			) : null}
			<EntryList title="New" entries={report.new} />
			<EntryList title="Updated" entries={report.updated} />
			<EntryList title="Unchanged" entries={report.unchanged} />
			{report.rejected.length > 0 ? (
				<section>
					<h3>Rejected ({report.rejected.length})</h3>
					<ul className={classes.errors}>
						{report.rejected.map((rejection) => (
							<li key={rejection.slug}>
								{rejection.slug || "(no slug)"}: {rejection.reasons.join("; ")}
							</li>
						))}
					</ul>
				</section>
			) : null}
			{result.diff.length > 0 ? (
				<section>
					<h3>Differences to the stored default profile</h3>
					<div className={classes.tableWrap}>
						<table className={classes.table}>
							<thead>
								<tr>
									<th scope="col">Change</th>
									<th scope="col">Section</th>
									<th scope="col">Key</th>
								</tr>
							</thead>
							<tbody>
								{result.diff.map((entry) => (
									<tr key={`${entry.change}-${entry.section}-${entry.key}`}>
										<td>{entry.change}</td>
										<td>{entry.section}</td>
										<td className={classes.mono}>{entry.key}</td>
									</tr>
								))}
							</tbody>
						</table>
					</div>
				</section>
			) : null}
			{result.issues.length > 0 ? (
				<section>
					<h3>Conversion notes</h3>
					<ul className={classes.errors}>
						{result.issues.map((issue) => (
							<li key={issue}>{issue}</li>
						))}
					</ul>
				</section>
			) : null}
		</section>
	);
}

/** Upload a profile or game document, preview what it changes with a dry run, then apply it. */
export function ImportExportDialog({ trigger, subject, onImported }: ImportExportDialogProps) {
	const [open, setOpen] = useState(false);
	const [bytes, setBytes] = useState<ArrayBuffer | null>(null);
	const [preview, setPreview] = useState<PortableReport | null>(null);
	const [applied, setApplied] = useState(false);

	const reset = () => {
		setBytes(null);
		setPreview(null);
		setApplied(false);
		check.reset();
		apply.reset();
	};

	const check = useMutation({
		mutationFn: (data: ArrayBuffer) => profilesApi.importDocument(data, true),
		onSuccess: setPreview,
	});
	const apply = useMutation({
		mutationFn: (data: ArrayBuffer) => profilesApi.importDocument(data, false),
		onSuccess: (report) => {
			setPreview(report);
			setApplied(true);
			onImported?.(report);
		},
	});

	const error = apply.error ?? check.error;
	const described = error ? describeError(error) : null;
	const hasAccepted = preview
		? preview.report.new.length + preview.report.updated.length > 0 || preview.shared_profile !== null || preview.diff.length > 0
		: false;

	return (
		<Dialog
			open={open}
			onOpenChange={(next) => {
				setOpen(next);
				if (!next) {
					reset();
				}
			}}
			trigger={trigger}
			title={`Import a ${subject}`}
			description="Choose an exported document. Nothing is written until you apply the import."
			footer={
				<>
					<DialogClose asChild>
						<Button intent="secondary">{applied ? "Close" : "Cancel"}</Button>
					</DialogClose>
					{!applied ? (
						<Button
							variant="filled"
							disabled={!preview || !hasAccepted || !bytes}
							pending={apply.isPending}
							onClick={() => bytes && apply.mutate(bytes)}
						>
							Apply import
						</Button>
					) : null}
				</>
			}
		>
			<div className={classes.stack}>
				<Field label="Document file" hint="JSON, or gzip-compressed JSON">
					{(control) => (
						<input
							{...control}
							type="file"
							accept=".json,.gz,application/json,application/gzip"
							onChange={async (event) => {
								const file = event.target.files?.[0];
								setPreview(null);
								setApplied(false);
								apply.reset();
								if (!file) {
									setBytes(null);
									return;
								}
								const data = await file.arrayBuffer();
								setBytes(data);
								check.mutate(data);
							}}
						/>
					)}
				</Field>
				{check.isPending ? <p role="status">Checking the document...</p> : null}
				{described ? <ErrorState message={described.message} {...(described.requestId ? { requestId: described.requestId } : {})} /> : null}
				{preview ? <ImportReportView result={preview} /> : null}
			</div>
		</Dialog>
	);
}
