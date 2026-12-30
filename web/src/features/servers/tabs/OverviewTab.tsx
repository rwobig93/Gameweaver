import { useMutation, useQueryClient } from "@tanstack/react-query";
import { useState } from "react";
import { MdNetworkCheck, MdUndo } from "react-icons/md";
import { KeyValueList, SimpleTable } from "@/components/data";
import { Section, Stack } from "@/components/layout";
import { Alert, Badge, Button, CodeBlock, ConfirmDestructive, Text, TextField, useToast } from "@/components/ui";
import { formatDateTime } from "@/features/hosts/format";
import { ApiError } from "@/lib/api/errors";
import { queryKeys } from "@/lib/api/keys";
import { type Game, type PortRole, type Reachability, type Server, serversApi } from "../api";
import { isStopped } from "../connect";
import { useFailureToast } from "../notify";
import { type ServerAccess, VERBS } from "../permissions";
import classes from "../Servers.module.css";

const ROLES: readonly PortRole[] = ["game", "peer", "query", "rcon"];
const ROLE_LABEL: Record<PortRole, string> = { game: "Game", peer: "Peer", query: "Query", rcon: "RCON" };

function ListeningText({ report }: { report: Reachability["ports"][number] }) {
	if (report.host_listening === null) {
		return <>Unknown</>;
	}
	return <>{report.host_listening ? "In use on the host" : "Free on the host"}</>;
}

function Reachable({ result }: { result: Reachability }) {
	return (
		<Stack>
			{result.local_check !== "ok" ? (
				<Alert tone="warning">
					{result.local_check === "host_offline" ? "The host is offline, so its ports could not be checked." : "The host could not check its ports."}
				</Alert>
			) : null}
			<SimpleTable
				caption="Port check"
				rows={result.ports}
				rowKey={(report) => `${report.role}-${report.transport}`}
				columns={[
					{ id: "role", header: "Role", primary: true, cell: (report) => ROLE_LABEL[report.role as PortRole] ?? report.role },
					{ id: "port", header: "Allocated", cell: (report) => `${report.port}/${report.transport}` },
					{ id: "uses", header: "Host uses", cell: (report) => report.host_port ?? "-" },
					{
						id: "state",
						header: "State",
						cell: (report) => (
							<>
								<ListeningText report={report} />
								{report.mismatch ? (
									<>
										{" "}
										<Badge tone="warning">Differs from allocation</Badge>
									</>
								) : null}
							</>
						),
					},
					{
						id: "probe",
						header: "Reachable from outside",
						cell: (report) =>
							report.probe ? `${report.probe.status} (${report.probe.address})` : result.probe === "disabled" ? "Not tested" : "-",
					},
				]}
			/>
			{result.firewall.length > 0 ? (
				<section aria-label="Firewall commands">
					<Stack gap="sm">
						<h3>Open the ports on the host</h3>
						<Text tone="muted">Nothing is changed for you. Run the commands that fit the host&apos;s firewall.</Text>
						{result.firewall.map((rule) => (
							<CodeBlock key={rule.command} code={rule.command} label={`${rule.tool} command`} />
						))}
					</Stack>
				</section>
			) : null}
		</Stack>
	);
}

function PortEditor({ server, access }: { server: Server; access: ServerAccess }) {
	const client = useQueryClient();
	const { toast } = useToast();
	const fail = useFailureToast();
	const [values, setValues] = useState<Record<PortRole, string>>({
		game: String(server.ports.game ?? ""),
		peer: String(server.ports.peer ?? ""),
		query: String(server.ports.query ?? ""),
		rcon: String(server.ports.rcon ?? ""),
	});
	const save = useMutation({
		mutationFn: () => {
			const changed: Partial<Record<PortRole, number>> = {};
			for (const role of ROLES) {
				const next = Number(values[role]);
				if (values[role].trim() !== "" && Number.isInteger(next) && next !== server.ports[role]) {
					changed[role] = next;
				}
			}
			return serversApi.setPorts(server, changed);
		},
		onSuccess: (saved) => {
			client.setQueryData(queryKeys.servers.detail(server.id), saved);
			toast({ title: "Ports saved", description: "A running server uses them after its next restart.", tone: "success" });
		},
		onError: (error) => {
			access.report(VERBS.edit, error);
			fail("Could not change the ports", error);
		},
	});
	const editable = access.can(VERBS.edit);
	return (
		<form
			onSubmit={(event) => {
				event.preventDefault();
				save.mutate();
			}}
		>
			<Stack>
				<div className={classes.fields}>
					{ROLES.filter((role) => server.ports[role] !== null).map((role) => (
						<TextField
							key={role}
							label={`${ROLE_LABEL[role]} port`}
							inputMode="numeric"
							value={values[role]}
							readOnly={!editable}
							onChange={(event) => setValues({ ...values, [role]: event.target.value })}
						/>
					))}
				</div>
				{editable ? (
					<div>
						<Button type="submit" intent="neutral" pending={save.isPending}>
							Save ports
						</Button>
					</div>
				) : null}
			</Stack>
		</form>
	);
}

export interface OverviewTabProps {
	server: Server;
	game: Game | undefined;
	access: ServerAccess;
	onUpdate: () => void;
}

/** Details, allocated ports against what the host holds, the reachability test and the game file actions. */
export function OverviewTab({ server, game, access, onUpdate }: OverviewTabProps) {
	const client = useQueryClient();
	const { toast } = useToast();
	const fail = useFailureToast();
	const [result, setResult] = useState<Reachability | null>(null);
	const test = useMutation({
		mutationFn: () => serversApi.reachability(server.id),
		onSuccess: setResult,
		onError: (error) => {
			access.report(VERBS.edit, error);
			const limited = error instanceof ApiError && error.status === 429;
			fail(limited ? "Wait a few seconds before testing again" : "Could not test the ports", error);
		},
	});
	const rollback = useMutation({
		mutationFn: () => serversApi.rollback(server.id),
		onSuccess: () => {
			toast({ title: "Rollback started", tone: "success" });
			void client.invalidateQueries({ queryKey: queryKeys.servers.activity(server.id) });
		},
		onError: (error) => {
			fail("Could not roll back", error);
			throw error;
		},
	});
	const canEdit = access.can(VERBS.edit);

	return (
		<Stack gap="lg">
			<Section title="Details">
				<KeyValueList
					items={[
						{ label: "Installed version", value: server.build_version || "-" },
						{ label: "Wanted state", value: server.desired_state === "running" ? "Running" : "Stopped" },
						{
							label: "Visibility",
							value: server.is_private ? "Private, only people with a grant see it" : "Visible to everyone who can see the host",
						},
						{
							label: "Passwords",
							value: `Join ${server.password_set ? "set" : "not set"}, admin ${server.admin_password_set ? "set" : "not set"}, RCON ${
								server.rcon_password_set ? "set" : "not set"
							}`,
						},
						{ label: "Created", value: formatDateTime(server.created_at) },
						{ label: "Last change", value: formatDateTime(server.updated_at) },
					]}
				/>
			</Section>
			<Section
				title="Ports"
				actions={
					canEdit ? (
						<Button intent="neutral" startIcon={<MdNetworkCheck aria-hidden="true" />} pending={test.isPending} onClick={() => test.mutate()}>
							Test ports
						</Button>
					) : null
				}
			>
				<PortEditor key={server.version} server={server} access={access} />
				<div role="status" aria-live="polite">
					{result ? (
						<Reachable result={result} />
					) : (
						<Text tone="muted">Test the ports to compare the allocation with what the host holds and to get firewall commands.</Text>
					)}
				</div>
			</Section>
			{server.actual_state === "not_installed" ? null : (
				<Section title="Game files">
					<Stack direction="row" gap="sm">
						<Button intent="neutral" onClick={onUpdate} disabled={!canEdit}>
							Update
						</Button>
						{game?.source_kind === "manual" ? (
							<ConfirmDestructive
								trigger={
									<Button intent="neutral" startIcon={<MdUndo aria-hidden="true" />} disabled={!canEdit || !isStopped(server)}>
										Roll back
									</Button>
								}
								targetName={server.name}
								verb="Roll back"
								consequences="The files of the version before the last update are put back. Files that changed since stay or move to .gameweaver/kept in the folder of the server. The server must be stopped."
								onConfirm={() => rollback.mutateAsync()}
							/>
						) : null}
					</Stack>
					{game?.source_kind === "manual" && !isStopped(server) ? <Text tone="muted">Stop the server to roll back.</Text> : null}
				</Section>
			)}
		</Stack>
	);
}
