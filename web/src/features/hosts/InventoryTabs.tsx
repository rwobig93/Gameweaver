import { Fragment } from "react";
import { EmptyState, Tabs } from "@/components/ui";
import { formatBytes } from "@/features/metrics/format";
import type { HostDetail } from "./api";
import { formatDateTime } from "./format";
import classes from "./Hosts.module.css";

function Facts({ items }: { items: ReadonlyArray<readonly [string, string]> }) {
	return (
		<dl className={classes.facts}>
			{items.map(([name, value]) => (
				<Fragment key={name}>
					<dt>{name}</dt>
					<dd>{value || "-"}</dd>
				</Fragment>
			))}
		</dl>
	);
}

/** What the host reported about itself, in the original app's General, OS, Hardware and Network groups. */
export function InventoryTabs({ host }: { host: HostDetail }) {
	const inventory = host.inventory;
	if (!inventory) {
		return <EmptyState title="No inventory yet" description="Woven reports its inventory when it connects. Connect the host to see its hardware." />;
	}
	const os = inventory.os;
	return (
		<Tabs
			label="Inventory"
			tabs={[
				{
					value: "general",
					label: "General",
					content: (
						<Facts
							items={[
								["Host id", host.id],
								["Enrolled", formatDateTime(host.created_at)],
								["Inventory received", formatDateTime(host.inventory_at)],
								["Woven version", host.woven_version],
								["Install kind", host.install_kind],
								["Target", host.target],
							]}
						/>
					),
				},
				{
					value: "os",
					label: "OS",
					content: os ? (
						<Facts
							items={[
								["System", `${os.name} ${os.version}`],
								["Kernel", os.kernel],
								["Architecture", os.arch],
								["Host name", os.hostname],
							]}
						/>
					) : (
						<p className={classes.muted}>This Woven did not report operating system details</p>
					),
				},
				{
					value: "hardware",
					label: "Hardware",
					content: (
						<div className={classes.stack}>
							<Facts
								items={[
									["CPU", inventory.cpu_model],
									["Logical cores", String(inventory.cpu_cores)],
									["Memory", formatBytes(inventory.memory_total_bytes)],
								]}
							/>
							<table className={classes.table}>
								<caption>Disks</caption>
								<thead>
									<tr>
										<th scope="col">Mount</th>
										<th scope="col">File system</th>
										<th scope="col">Free</th>
										<th scope="col">Total</th>
									</tr>
								</thead>
								<tbody>
									{inventory.disks.map((disk) => (
										<tr key={disk.mount}>
											<th scope="row">{disk.mount}</th>
											<td>{disk.fs ?? "-"}</td>
											<td>{formatBytes(disk.free_bytes)}</td>
											<td>{formatBytes(disk.total_bytes)}</td>
										</tr>
									))}
								</tbody>
							</table>
						</div>
					),
				},
				{
					value: "network",
					label: "Network",
					content:
						inventory.nics.length === 0 ? (
							<p className={classes.muted}>No network interfaces reported</p>
						) : (
							<table className={classes.table}>
								<caption>Network interfaces</caption>
								<thead>
									<tr>
										<th scope="col">Name</th>
										<th scope="col">Addresses</th>
									</tr>
								</thead>
								<tbody>
									{inventory.nics.map((nic) => (
										<tr key={nic.name}>
											<th scope="row">{nic.name}</th>
											<td>{nic.addresses.join(", ") || "-"}</td>
										</tr>
									))}
								</tbody>
							</table>
						),
				},
			]}
		/>
	);
}
