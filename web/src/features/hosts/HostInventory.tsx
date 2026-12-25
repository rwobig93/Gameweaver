import { KeyValueList, SimpleTable } from "@/components/data";
import { Section, Stack } from "@/components/layout";
import { EmptyState, Text } from "@/components/ui";
import { formatBytes } from "@/features/metrics/format";
import type { HostDetail } from "./api";
import { formatDateTime } from "./format";

function facts(items: ReadonlyArray<readonly [string, string]>) {
	return <KeyValueList items={items.map(([label, value]) => ({ label, value: value || "-" }))} />;
}

/** What the host reported about itself, in the original app's General, OS, Hardware and Network groups. */
export function HostInventory({ host }: { host: HostDetail }) {
	const inventory = host.inventory;
	if (!inventory) {
		return <EmptyState title="No inventory yet" description="Woven reports its inventory when it connects. Connect the host to see its hardware." />;
	}
	const os = inventory.os;
	return (
		<Stack gap="lg">
			<Section title="General">
				{facts([
					["Host id", host.id],
					["Enrolled", formatDateTime(host.created_at)],
					["Inventory received", formatDateTime(host.inventory_at)],
					["Install kind", host.install_kind],
					["Target", host.target],
				])}
			</Section>
			<Section title="Operating system">
				{os ? (
					facts([
						["System", `${os.name} ${os.version}`],
						["Kernel", os.kernel],
						["Architecture", os.arch],
						["Host name", os.hostname],
					])
				) : (
					<Text tone="muted">This Woven did not report operating system details</Text>
				)}
			</Section>
			<Section title="Hardware">
				{facts([
					["CPU", inventory.cpu_model],
					["Logical cores", String(inventory.cpu_cores)],
					["Memory", formatBytes(inventory.memory_total_bytes)],
				])}
			</Section>
			<Section title="Disks" flush>
				<SimpleTable
					caption="Disks"
					rows={inventory.disks}
					rowKey={(disk) => disk.mount}
					columns={[
						{ id: "mount", header: "Mount", primary: true, cell: (disk) => disk.mount },
						{ id: "fs", header: "File system", cell: (disk) => disk.fs ?? "-" },
						{ id: "free", header: "Free", align: "end", cell: (disk) => formatBytes(disk.free_bytes) },
						{ id: "total", header: "Total", align: "end", cell: (disk) => formatBytes(disk.total_bytes) },
					]}
				/>
			</Section>
			<Section title="Network" flush={inventory.nics.length > 0}>
				{inventory.nics.length === 0 ? (
					<Text tone="muted">No network interfaces reported</Text>
				) : (
					<SimpleTable
						caption="Network interfaces"
						rows={inventory.nics}
						rowKey={(nic) => nic.name}
						columns={[
							{ id: "name", header: "Name", primary: true, cell: (nic) => nic.name },
							{ id: "addresses", header: "Addresses", cell: (nic) => nic.addresses.join(", ") || "-" },
						]}
					/>
				)}
			</Section>
		</Stack>
	);
}
