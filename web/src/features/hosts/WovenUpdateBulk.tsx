import { useQueryClient } from "@tanstack/react-query";
import { useRef, useState } from "react";
import { MdSystemUpdateAlt } from "react-icons/md";
import { Stack } from "@/components/layout";
import { Button, Checkbox, CheckboxGroup, Dialog, Text, TextField } from "@/components/ui";
import { describeError } from "@/lib/api/describeError";
import { queryKeys } from "@/lib/api/keys";
import type { HostSummary } from "./api";
import classes from "./Hosts.module.css";
import { ReleaseNotesLink, safeNotesUrl } from "./ReleaseNotesLink";
import { describeReason, describeSource, FINAL_STATES, wovenUpdateApi } from "./wovenUpdate";

/** Largest stage the dialog offers. */
const MAX_STAGE = 50;
/** How often a stage's updates are checked. */
const POLL_MS = 3000;
/** Longest wait for one stage: the drain, the download and the health window. */
const STAGE_TIMEOUT_MS = 30 * 60 * 1000;

interface Line {
	id: number;
	hostId: string;
	name: string;
	text: string;
	failed: boolean;
}

function sleep(ms: number): Promise<void> {
	return new Promise((resolve) => setTimeout(resolve, ms));
}

/** Waits until every activity ended; returns the ids that did not succeed. */
async function settle(ids: string[]): Promise<string[]> {
	const deadline = Date.now() + STAGE_TIMEOUT_MS;
	let open = [...ids];
	const failed: string[] = [];
	while (open.length > 0 && Date.now() < deadline) {
		await sleep(POLL_MS);
		const views = await Promise.all(open.map((id) => wovenUpdateApi.activity(id)));
		open = [];
		for (const view of views) {
			if (!FINAL_STATES.has(view.state)) {
				open.push(view.id);
			} else if (view.state !== "succeeded") {
				failed.push(view.host_id);
			}
		}
	}
	return failed;
}

/** Hosts list action: push each selected host its own Woven target, N hosts at a time, stopping at the first failed stage. */
export function WovenUpdateBulk({ hosts }: { hosts: HostSummary[] }) {
	const client = useQueryClient();
	const candidates = hosts.filter((host) => host.update_available && host.update.version);
	const blocked = hosts.filter((host) => !host.update_available && host.update.state === "unavailable");
	const notes = new Map<string, string>();
	for (const host of candidates) {
		const url = safeNotesUrl(host.update.notes_url);
		if (url && host.update.version) {
			notes.set(host.update.version, url);
		}
	}
	const [open, setOpen] = useState(false);
	const [selected, setSelected] = useState<Set<string>>(new Set());
	const [stage, setStage] = useState("5");
	const [running, setRunning] = useState(false);
	const [lines, setLines] = useState<Line[]>([]);
	const nextLine = useRef(0);
	const stageSize = Number.parseInt(stage, 10);
	const stageError = Number.isInteger(stageSize) && stageSize >= 1 && stageSize <= MAX_STAGE ? undefined : `Between 1 and ${MAX_STAGE}`;

	if (candidates.length === 0 && blocked.length === 0) {
		return null;
	}

	const log = (line: Omit<Line, "id">) => {
		nextLine.current += 1;
		const id = nextLine.current;
		setLines((current) => [...current, { ...line, id }]);
	};

	async function run() {
		setRunning(true);
		setLines([]);
		const chosen = candidates.filter((host) => selected.has(host.id));
		try {
			for (let start = 0; start < chosen.length; start += stageSize) {
				const slice = chosen.slice(start, start + stageSize);
				const byVersion = new Map<string, HostSummary[]>();
				for (const host of slice) {
					const version = host.update.version ?? "";
					byVersion.set(version, [...(byVersion.get(version) ?? []), host]);
				}
				const queued: string[] = [];
				for (const [version, group] of byVersion) {
					const result = await wovenUpdateApi.pushMany(
						group.map((host) => host.id),
						version,
					);
					for (const item of result.hosts) {
						const name = group.find((host) => host.id === item.host_id)?.name ?? item.host_id;
						if (item.outcome === "queued" && item.command_id) {
							queued.push(item.command_id);
							log({
								hostId: item.host_id,
								name,
								text: `queued ${version} (${describeSource({ source: item.source, fallback: item.source === "release_fallback" })})`,
								failed: false,
							});
						} else {
							log({ hostId: item.host_id, name, text: `skipped: ${describeReason(item.reason ?? item.code)}`, failed: false });
						}
					}
				}
				const failed = await settle(queued);
				if (failed.length > 0) {
					for (const hostId of failed) {
						log({
							hostId,
							name: hosts.find((host) => host.id === hostId)?.name ?? hostId,
							text: "the update did not succeed; later stages were not started",
							failed: true,
						});
					}
					break;
				}
			}
		} catch (failure) {
			log({ hostId: "", name: "", text: describeError(failure).message, failed: true });
		} finally {
			setRunning(false);
			void client.invalidateQueries({ queryKey: queryKeys.hosts.lists() });
		}
	}

	return (
		<Dialog
			open={open}
			onOpenChange={(next) => {
				if (!running) {
					setOpen(next);
					if (next) {
						setSelected(new Set(candidates.filter((host) => !host.update.previously_failed).map((host) => host.id)));
						setLines([]);
					}
				}
			}}
			trigger={
				<Button intent="neutral" startIcon={<MdSystemUpdateAlt aria-hidden="true" />}>
					Update Woven
				</Button>
			}
			title="Update Woven on several hosts"
			description="Each host gets its own target version and build. Running game servers stay up; each Woven waits for its running commands first. Hosts that already failed a version are skipped."
		>
			<CheckboxGroup label="Hosts with an update">
				{candidates.map((host) => (
					<Checkbox
						key={host.id}
						checked={selected.has(host.id)}
						disabled={running}
						onCheckedChange={(checked) => {
							const next = new Set(selected);
							if (checked) {
								next.add(host.id);
							} else {
								next.delete(host.id);
							}
							setSelected(next);
						}}
						label={
							<>
								{host.name}: {host.woven_version} to {host.update.version} ({describeSource(host.update)})
								{host.update.previously_failed ? (
									<Text as="span" tone="warning">
										{" "}
										failed before
									</Text>
								) : null}
							</>
						}
					/>
				))}
				{blocked.map((host) => (
					<Text key={host.id} tone="muted">
						{host.name}: skipped, {describeReason(host.update.reason)}
					</Text>
				))}
			</CheckboxGroup>
			{[...notes].map(([version, url]) => (
				<ReleaseNotesLink key={version} url={url} version={version} />
			))}
			<TextField
				label="Hosts per stage"
				inputMode="numeric"
				value={stage}
				error={stageError}
				disabled={running}
				onChange={(event) => setStage(event.target.value)}
			/>
			{lines.length > 0 ? (
				<ul className={classes.links} aria-label="Progress" aria-live="polite">
					{lines.map((line) => (
						<li key={line.id}>
							<Text as="span" tone={line.failed ? "error" : "default"}>
								{line.name ? `${line.name}: ` : null}
								{line.text}
							</Text>
						</li>
					))}
				</ul>
			) : null}
			<Stack direction="row" gap="sm">
				<Button variant="filled" pending={running} disabled={Boolean(stageError) || selected.size === 0} onClick={() => void run()}>
					Update {selected.size} {selected.size === 1 ? "host" : "hosts"}
				</Button>
			</Stack>
		</Dialog>
	);
}
