import { useMutation, useQueryClient } from "@tanstack/react-query";
import { useState } from "react";
import { MdNetworkCheck, MdUndo } from "react-icons/md";
import { Badge, Button, ConfirmDestructive, CopyButton, SectionHeader, TextField, useToast } from "@/components/ui";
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
		<div className={classes.stack}>
			{result.local_check !== "ok" ? (
				<p className={classes.banner} role="status">
					{result.local_check === "host_offline" ? "The host is offline, so its ports could not be checked." : "The host could not check its ports."}
				</p>
			) : null}
			<div className={classes.tableWrap}>
				<table className={classes.table}>
					<caption className="gw-sr-only">Port check</caption>
					<thead>
						<tr>
							<th scope="col">Role</th>
							<th scope="col">Allocated</th>
							<th scope="col">Host uses</th>
							<th scope="col">State</th>
							<th scope="col">Reachable from outside</th>
						</tr>
					</thead>
					<tbody>
						{result.ports.map((report) => (
							<tr key={`${report.role}-${report.transport}`}>
								<th scope="row">{ROLE_LABEL[report.role as PortRole] ?? report.role}</th>
								<td>
									{report.port}/{report.transport}
								</td>
								<td>{report.host_port ?? "-"}</td>
								<td>
									<ListeningText report={report} />
									{report.mismatch ? (
										<>
											{" "}
											<Badge tone="warning">Differs from allocation</Badge>
										</>
									) : null}
								</td>
								<td>{report.probe ? `${report.probe.status} (${report.probe.address})` : result.probe === "disabled" ? "Not tested" : "-"}</td>
							</tr>
						))}
					</tbody>
				</table>
			</div>
			{result.firewall.length > 0 ? (
				<section aria-label="Firewall commands" className={classes.stack}>
					<h3>Open the ports on the host</h3>
					<p className={classes.muted}>Nothing is changed for you. Run the commands that fit the host&apos;s firewall.</p>
					{result.firewall.map((rule) => (
						<div key={rule.command} className={classes.row}>
							<code className={classes.code}>{rule.command}</code>
							<CopyButton text={rule.command} label={`Copy ${rule.tool} command`} />
						</div>
					))}
				</section>
			) : null}
		</div>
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
			className={classes.stack}
			onSubmit={(event) => {
				event.preventDefault();
				save.mutate();
			}}
		>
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
				<div className={classes.row}>
					<Button type="submit" pending={save.isPending}>
						Save ports
					</Button>
				</div>
			) : null}
		</form>
	);
}

export interface OverviewTabProps {
	server: Server;
	game: Game | undefined;
	hostName: string | undefined;
	access: ServerAccess;
	onUpdate: () => void;
}

/** Details, allocated ports against what the host holds, the reachability test and the game file actions. */
export function OverviewTab({ server, game, hostName, access, onUpdate }: OverviewTabProps) {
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
		<div className={classes.stack}>
			<section className={classes.stack} aria-label="Details">
				<SectionHeader title="Details" level={2} />
				<dl className={classes.facts}>
					<dt>Game</dt>
					<dd>{game?.name ?? "Unknown game"}</dd>
					<dt>Host</dt>
					<dd>{hostName ?? "-"}</dd>
					<dt>Installed version</dt>
					<dd>{server.build_version || "-"}</dd>
					<dt>Wanted state</dt>
					<dd>{server.desired_state === "running" ? "Running" : "Stopped"}</dd>
					<dt>Visibility</dt>
					<dd>{server.is_private ? "Private, only people with a grant see it" : "Visible to everyone who can see the host"}</dd>
					<dt>Passwords</dt>
					<dd>
						Join {server.password_set ? "set" : "not set"}, admin {server.admin_password_set ? "set" : "not set"}, RCON{" "}
						{server.rcon_password_set ? "set" : "not set"}
					</dd>
					<dt>Created</dt>
					<dd>{formatDateTime(server.created_at)}</dd>
					<dt>Last change</dt>
					<dd>{formatDateTime(server.updated_at)}</dd>
				</dl>
			</section>
			<section className={classes.stack} aria-label="Ports">
				<SectionHeader
					title="Ports"
					level={2}
					actions={
						canEdit ? (
							<Button startIcon={<MdNetworkCheck aria-hidden="true" />} pending={test.isPending} onClick={() => test.mutate()}>
								Test ports
							</Button>
						) : null
					}
				/>
				<PortEditor key={server.version} server={server} access={access} />
				<div role="status" aria-live="polite">
					{result ? (
						<Reachable result={result} />
					) : (
						<p className={classes.muted}>Test the ports to compare the allocation with what the host holds and to get firewall commands.</p>
					)}
				</div>
			</section>
			<section className={classes.stack} aria-label="Game files">
				<SectionHeader title="Game files" level={2} />
				<div className={classes.row}>
					<Button onClick={onUpdate} disabled={!canEdit}>
						{server.actual_state === "not_installed" ? "Install" : "Update"}
					</Button>
					{game?.source_kind === "manual" ? (
						<ConfirmDestructive
							trigger={
								<Button intent="warning" startIcon={<MdUndo aria-hidden="true" />} disabled={!canEdit || !isStopped(server)}>
									Roll back
								</Button>
							}
							targetName={server.name}
							verb="Roll back"
							consequences="The files the last install or update replaced are put back. The server must be stopped."
							onConfirm={() => rollback.mutateAsync()}
						/>
					) : null}
				</div>
				{game?.source_kind === "manual" && !isStopped(server) ? <p className={classes.muted}>Stop the server to roll back.</p> : null}
			</section>
		</div>
	);
}
