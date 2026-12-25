import { useQuery, useQueryClient } from "@tanstack/react-query";
import { type FormEvent, useState } from "react";
import { ActionBar, Section, Stack } from "@/components/layout";
import { Alert, AlertDialog, Button, Card, ErrorState, FormRow, Select, Skeleton, Text, TextField, useToast } from "@/components/ui";
import { describeError } from "@/lib/api/describeError";
import { queryKeys } from "@/lib/api/keys";
import { type Allotment, type AllotmentChange, hostsApi } from "./api";

/** What a public host means for the host owner, shown wherever the visibility is. */
export const PUBLIC_HOST_NOTE =
	"Servers of other accounts on a public host run inside this host owner's trust boundary. They share the game user and the servers directory, so they and their mods can read and change each other's server files and the owner's.";

const LIMITS = { servers: 100_000, cpu: 100, ram: 16_777_216, disk: 1_048_576 } as const;

interface Draft {
	visibility: string;
	maxServers: string;
	maxPerUser: string;
	cpu: string;
	ram: string;
	disk: string;
}

function draftOf(allotment: Allotment): Draft {
	return {
		visibility: allotment.visibility,
		maxServers: allotment.max_servers === null ? "" : String(allotment.max_servers),
		maxPerUser: allotment.max_servers_per_user === null ? "" : String(allotment.max_servers_per_user),
		cpu: String(allotment.reserve_cpu_pct),
		ram: String(allotment.reserve_ram_mb),
		disk: String(allotment.reserve_disk_gb),
	};
}

function whole(text: string, min: number, max: number, label: string): { ok: true; value: number } | { ok: false; message: string } {
	const trimmed = text.trim();
	if (!/^\d+$/.test(trimmed) || Number(trimmed) < min || Number(trimmed) > max) {
		return { ok: false, message: `${label}: a whole number from ${min} to ${max}` };
	}
	return { ok: true, value: Number(trimmed) };
}

type Parsed = { ok: true; change: Omit<AllotmentChange, "confirm_public"> } | { ok: false; errors: Record<string, string> };

/** Checks the form the way the server does; an empty limit means no limit. */
export function parseDraft(draft: Draft): Parsed {
	const errors: Record<string, string> = {};
	const limit = (key: string, text: string, label: string): number | null => {
		if (text.trim() === "") {
			return null;
		}
		const parsed = whole(text, 1, LIMITS.servers, label);
		if (!parsed.ok) {
			errors[key] = parsed.message;
			return null;
		}
		return parsed.value;
	};
	const reserve = (key: string, text: string, max: number, label: string): number => {
		const parsed = whole(text, 0, max, label);
		if (!parsed.ok) {
			errors[key] = parsed.message;
			return 0;
		}
		return parsed.value;
	};
	const change = {
		visibility: draft.visibility,
		max_servers: limit("maxServers", draft.maxServers, "Servers"),
		max_servers_per_user: limit("maxPerUser", draft.maxPerUser, "Servers per account"),
		reserve_cpu_pct: reserve("cpu", draft.cpu, LIMITS.cpu, "CPU"),
		reserve_ram_mb: reserve("ram", draft.ram, LIMITS.ram, "Memory"),
		reserve_disk_gb: reserve("disk", draft.disk, LIMITS.disk, "Disk"),
	};
	return Object.keys(errors).length > 0 ? { ok: false, errors } : { ok: true, change };
}

/** Visibility, server limits and resource reserves of a host, with the servers on it now. */
export function AllotmentPanel({ hostId }: { hostId: string }) {
	const query = useQuery({ queryKey: queryKeys.hosts.allotment(hostId), queryFn: () => hostsApi.allotment(hostId) });
	if (query.isPending) {
		return (
			<Card>
				<Skeleton shape="block" />
			</Card>
		);
	}
	if (query.isError) {
		const error = describeError(query.error);
		return <ErrorState message={error.message} {...(error.requestId ? { requestId: error.requestId } : {})} onRetry={() => void query.refetch()} />;
	}
	return <AllotmentForm hostId={hostId} allotment={query.data} />;
}

function AllotmentForm({ hostId, allotment }: { hostId: string; allotment: Allotment }) {
	const client = useQueryClient();
	const { toast } = useToast();
	const [draft, setDraft] = useState<Draft>(() => draftOf(allotment));
	const [asking, setAsking] = useState(false);
	const [pending, setPending] = useState(false);
	const parsed = parseDraft(draft);
	const errors = parsed.ok ? {} : parsed.errors;
	const dirty = JSON.stringify(draft) !== JSON.stringify(draftOf(allotment));
	const becomesPublic = draft.visibility === "public" && allotment.visibility !== "public";
	const set = (key: keyof Draft) => (value: string) => setDraft((current) => ({ ...current, [key]: value }));

	const send = async () => {
		if (!parsed.ok) {
			return;
		}
		setPending(true);
		try {
			const saved = await hostsApi.setAllotment(hostId, { ...parsed.change, confirm_public: becomesPublic });
			client.setQueryData(queryKeys.hosts.allotment(hostId), saved);
			void client.invalidateQueries({ queryKey: queryKeys.hosts.lists() });
			setDraft(draftOf(saved));
			setAsking(false);
			toast({ title: "Allotment saved", tone: "success" });
		} catch (error) {
			const described = describeError(error);
			toast({
				title: "Could not save the allotment",
				description: described.message,
				tone: "error",
				...(described.requestId ? { copyText: described.requestId } : {}),
			});
		} finally {
			setPending(false);
		}
	};

	const submit = (event: FormEvent) => {
		event.preventDefault();
		if (!parsed.ok || !dirty) {
			return;
		}
		if (becomesPublic) {
			setAsking(true);
		} else {
			void send();
		}
	};

	const field = (key: keyof Draft, label: string, hint: string) => (
		<TextField
			label={label}
			hint={hint}
			value={draft[key]}
			error={errors[key] ?? null}
			inputMode="numeric"
			autoComplete="off"
			onChange={(event) => set(key)(event.target.value)}
		/>
	);

	return (
		<form onSubmit={submit} noValidate>
			<Stack gap="lg">
				<Section title="Visibility">
					<Text tone="muted">
						{allotment.usage.servers} {allotment.usage.servers === 1 ? "server" : "servers"} from {allotment.usage.users}{" "}
						{allotment.usage.users === 1 ? "account" : "accounts"}
					</Text>
					{allotment.visibility === "public" ? (
						<Alert tone="warning" role="note">
							{PUBLIC_HOST_NOTE}
						</Alert>
					) : null}
					<Select
						label="Visibility"
						showLabel
						value={draft.visibility}
						onValueChange={set("visibility")}
						options={[
							{ value: "public", label: "Public: every signed-in account may create servers" },
							{ value: "private", label: "Private: only accounts with a grant on the host" },
						]}
					/>
				</Section>
				<Section title="Limits">
					<FormRow>
						{field("maxServers", "Most servers on the host", "Leave empty for no limit")}
						{field("maxPerUser", "Most servers per account", "Leave empty for no limit")}
					</FormRow>
				</Section>
				<Section title="Reserves">
					<FormRow>
						{field("cpu", "CPU kept free (%)", "A new server is refused while the host is busier than the rest")}
						{field("ram", "Memory kept free (MB)", "Added to the memory the game needs")}
						{field("disk", "Disk kept free (GB)", "Added to the disk space the game needs")}
					</FormRow>
				</Section>
				<ActionBar>
					<Button type="submit" intent="primary" variant="filled" pending={pending && !asking} disabled={!parsed.ok || !dirty}>
						Save
					</Button>
					<Button intent="neutral" disabled={!dirty} onClick={() => setDraft(draftOf(allotment))}>
						Reset
					</Button>
				</ActionBar>
			</Stack>
			<AlertDialog
				open={asking}
				onOpenChange={setAsking}
				title="Make this host public?"
				description={PUBLIC_HOST_NOTE}
				actionLabel="Make public"
				actionIntent="warning"
				actionPending={pending}
				onAction={() => void send()}
			/>
		</form>
	);
}
