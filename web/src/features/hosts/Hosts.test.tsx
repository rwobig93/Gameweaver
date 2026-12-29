import { act, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { CardGrid } from "@/components/data";
import type { EventPayload } from "@/lib/protocol/gen/browser/EventPayload";
import { axeViolations } from "@/test/axe";
import { renderWithApp } from "@/test/renderApp";
import { AddHostDialog } from "./AddHostDialog";
import { type HostDetail, type HostEnrollmentView, type HostSummary, hostsApi } from "./api";
import { checkPortRanges, formatCountdown, portInRanges } from "./format";
import { HostCard } from "./HostCard";
import { HostDetailPage } from "./HostDetailPage";
import { PortRangesEditor } from "./PortRangesEditor";
import { wovenInstallersApi } from "./WovenInstallFromServer";

const topics = new Map<string, (payload: EventPayload, seq: number) => void>();

vi.mock("@/lib/ws/useTopic", () => ({
	useTopic: (topic: string | null, onEvent: (payload: EventPayload, seq: number) => void) => {
		if (topic) {
			topics.set(topic, onEvent);
		}
		return { kind: "live", lastSeenAt: 1 };
	},
}));

const NOW = Date.parse("2026-12-19T10:00:00Z");

function summary(over: Partial<HostSummary> = {}): HostSummary {
	return {
		id: "h1",
		name: "Box",
		status: "online",
		os: "linux",
		arch: "x86_64",
		visibility: "private",
		enabled: true,
		woven_version: "1.2.0",
		last_seen_at: null,
		update_available: false,
		update: { state: "up_to_date" },
		...over,
	} as HostSummary;
}

function detail(over: Partial<HostDetail> = {}): HostDetail {
	return {
		...summary(),
		created_at: "2026-12-01T00:00:00Z",
		connected_at: "2026-12-19T09:00:00Z",
		failed_versions: [],
		inventory: null,
		inventory_at: null,
		last_connection_error: null,
		warnings: [],
		certificate_expires_at: null,
		metrics: {
			at: "2026-12-19T10:00:00Z",
			cpu_percent: 25,
			disks: [],
			load_average: null,
			memory_total_bytes: 8 * 1024 ** 3,
			memory_used_bytes: 2 * 1024 ** 3,
			net_rx_bytes_per_sec: 2048,
			net_tx_bytes_per_sec: 1024,
			uptime_secs: 7200,
		},
		port_ranges: "27015-27050",
		protocol: 1,
		...over,
	} as HostDetail;
}

type HostInstall = HostEnrollmentView["install"];

function commands(source: string) {
	return { linux: `install from ${source} on linux`, windows: `install from ${source} on windows` };
}

function install(over: Partial<HostInstall> = {}): HostInstall {
	return {
		default_source: "server",
		version: "1.2.0",
		server: { status: "ready", commands: commands("server") },
		release: { status: "ready", github: commands("github"), gitlab: commands("gitlab") },
		...over,
	};
}

/** Opens the dialog and creates a token for an enrollment with the given install commands. */
async function createToken(over: Partial<HostInstall> = {}) {
	const user = userEvent.setup();
	vi.spyOn(hostsApi, "all").mockResolvedValue([summary()]);
	const create = vi.spyOn(hostsApi, "createEnrollment").mockResolvedValue(enrollment({ install: install(over) }));
	await renderWithApp(<AddHostDialog />);
	await user.click(screen.getByRole("button", { name: "Add host" }));
	await user.click(screen.getByRole("button", { name: "Create token" }));
	await screen.findByRole("tablist", { name: "Download source" });
	return { user, create };
}

function enrollment(over: Partial<HostEnrollmentView> = {}): HostEnrollmentView {
	return {
		id: "t1",
		token: "a".repeat(64),
		label: "",
		expires_at: new Date(Date.now() + 30 * 60_000).toISOString(),
		server_url: "https://gw.test:7443",
		ca_sha256: "b".repeat(64),
		commands: {
			linux: "gw-woven enroll",
			linux_package: "/usr/bin/gw-woven enroll",
			windows: "gw-woven.exe enroll",
		},
		install: install(),
		...over,
	};
}

afterEach(() => {
	topics.clear();
	vi.restoreAllMocks();
});

describe("format helpers", () => {
	it("validates port ranges like the server", () => {
		expect(checkPortRanges(" 27015-27050, 7777 ")).toEqual({ ok: true, value: "27015-27050,7777" });
		expect(checkPortRanges("")).toEqual({ ok: true, value: "" });
		for (const bad of ["80", "27050-27015", "70000", "abc", "1024-"]) {
			expect(checkPortRanges(bad).ok).toBe(false);
		}
		expect(portInRanges("27015-27050,7777", 7777)).toBe(true);
		expect(portInRanges("27015-27050", 7777)).toBe(false);
		expect(portInRanges("", 7777)).toBe(true);
	});

	it("counts down to the expiry and stops at it", () => {
		expect(formatCountdown("2026-12-19T10:30:00Z", NOW)).toBe("30:00");
		expect(formatCountdown("2026-12-19T10:00:00Z", NOW)).toBeNull();
	});
});

describe("HostCard", () => {
	it("shows live gauges and the network rate, and updates from the topic", async () => {
		vi.spyOn(hostsApi, "get").mockResolvedValue(detail());
		await renderWithApp(<HostCard host={summary()} serverCount={2} />);
		expect(await screen.findByRole("img", { name: "CPU 25%" })).toBeInTheDocument();
		expect(screen.getByText(/Network in 2\.0 KiB\/s, out 1\.0 KiB\/s/)).toBeInTheDocument();
		act(() => {
			topics.get("host:h1")?.(
				{
					type: "host_metrics",
					at: "x",
					cpu_tenths: 900,
					memory_used_bytes: 1,
					memory_total_bytes: 2,
					net_rx_bytes_per_sec: 4096,
					net_tx_bytes_per_sec: 0,
				},
				1,
			);
		});
		expect(await screen.findByRole("img", { name: "CPU 90%" })).toBeInTheDocument();
		expect(screen.getByText(/in 4\.0 KiB\/s/)).toBeInTheDocument();
	});

	it("shows an offline notice instead of gauges", async () => {
		const { container } = await renderWithApp(
			<CardGrid>
				<HostCard host={summary({ status: "offline", last_seen_at: "2026-12-19T08:00:00Z" })} serverCount={0} now={() => NOW} />
			</CardGrid>,
		);
		expect(await screen.findByText(/Offline since/)).toBeInTheDocument();
		expect(screen.queryByRole("img", { name: /CPU/ })).not.toBeInTheDocument();
		expect(await axeViolations(container)).toEqual([]);
	});
});

describe("AddHostDialog", () => {
	it("shows the command once and flips to connected when the new host comes online", async () => {
		const user = userEvent.setup();
		vi.spyOn(hostsApi, "all").mockResolvedValueOnce([summary()]);
		vi.spyOn(hostsApi, "createEnrollment").mockResolvedValue(enrollment());
		await renderWithApp(<AddHostDialog />);
		await user.click(screen.getByRole("button", { name: "Add host" }));
		await user.click(screen.getByRole("button", { name: "Create token" }));
		expect(await screen.findByText("install from server on linux")).toBeInTheDocument();
		expect(screen.getByText(/Token expires in/)).toBeInTheDocument();
		expect(await screen.findByText("Waiting for Woven to connect...")).toBeInTheDocument();

		vi.spyOn(hostsApi, "all").mockResolvedValue([summary(), summary({ id: "h2", name: "Fresh" })]);
		await user.click(screen.getByRole("button", { name: "Windows" }));
		expect(await screen.findByText("install from server on windows")).toBeInTheDocument();
		await waitFor(() => expect(screen.getByText("Connected: Fresh")).toBeInTheDocument(), { timeout: 5000 });

		await user.click(screen.getByRole("button", { name: "Done" }));
		await user.click(screen.getByRole("button", { name: "Add host" }));
		expect(screen.queryByText("a".repeat(64))).not.toBeInTheDocument();
		expect(screen.getByRole("button", { name: "Create token" })).toBeInTheDocument();
	}, 15_000);

	it.each([
		["server", "From this server", "install from server on linux"],
		["release", "From GitHub or GitLab", "install from github on linux"],
	] as const)("opens on the %s source when it is the default", async (source, tab, command) => {
		await createToken({ default_source: source });
		expect(screen.getByRole("tab", { name: tab })).toHaveAttribute("aria-selected", "true");
		expect(screen.getByText(command)).toBeInTheDocument();
	});

	it("offers GitHub first, switches to GitLab and keeps the chosen system", async () => {
		const { user, create } = await createToken({ default_source: "release" });
		const source = screen.getByRole("combobox", { name: "Download from" });
		expect(source).toHaveTextContent("GitHub");
		await user.click(screen.getByRole("button", { name: "Windows" }));
		expect(screen.getByText("install from github on windows")).toBeInTheDocument();
		expect(screen.getByText(/elevated PowerShell/)).toBeInTheDocument();
		await user.click(source);
		await user.click(await screen.findByRole("option", { name: "GitLab" }));
		expect(screen.getByText("install from gitlab on windows")).toBeInTheDocument();
		await user.click(screen.getByRole("tab", { name: "From this server" }));
		expect(screen.getByText("install from server on windows")).toBeInTheDocument();
		expect(screen.getByText(/Windows 10 and Server 2019 cannot use this command/)).toHaveTextContent("Use the From GitHub or GitLab tab.");
		expect(create).toHaveBeenCalledTimes(1);
	});

	it("keeps the token out of every command and gives it its own copy button", async () => {
		const { user } = await createToken();
		await user.click(screen.getByText("Other ways to install"));
		expect(screen.getByRole("button", { name: "Copy one-time token" })).toBeInTheDocument();
		expect(screen.getAllByText("a".repeat(64))).toHaveLength(1);
	});

	it.each([
		["github", "gitlab", "GitHub"],
		["gitlab", "github", "GitLab"],
	] as const)("preselects the only release host when %s is missing", async (missing, offered, name) => {
		await createToken({ default_source: "release", release: { status: "ready", github: commands("github"), gitlab: commands("gitlab"), [missing]: null } });
		expect(screen.getByText(`install from ${offered} on linux`)).toBeInTheDocument();
		expect(screen.getByText(new RegExp(`${name} is not offered`))).toBeInTheDocument();
	});

	it.each([
		["server", "verifying", /still verifying its Woven bundle after starting.*This is temporary/],
		["server", "unavailable", /No command from this server.*Use the From GitHub or GitLab tab\./],
		["release", "unavailable", /No command for a release.*Use the From this server tab\./],
	] as const)("explains why the %s source is %s", async (source, status, notice) => {
		await createToken({
			default_source: source,
			...(source === "server" ? { server: { status, commands: null } } : { release: { status: "unavailable", github: null, gitlab: null } }),
		});
		expect(screen.getByRole("note")).toHaveTextContent(notice);
		expect(screen.queryByRole("button", { name: "Copy install command" })).not.toBeInTheDocument();
	});

	it("points to the other ways when neither source has a command", async () => {
		const { user } = await createToken({
			server: { status: "verifying", commands: null },
			release: { status: "unavailable", github: null, gitlab: null },
		});
		await user.click(screen.getByRole("tab", { name: "From GitHub or GitLab" }));
		expect(screen.getByRole("note")).toHaveTextContent(/still verifying.*use Other ways to install below/);
	});

	it("keeps the other ways to install complete", async () => {
		vi.spyOn(wovenInstallersApi, "list").mockResolvedValue({
			status: "verified",
			version: "1.2.0",
			reason: null,
			manifest_file: "woven-bundle.json",
			signature_file: "woven-bundle.json.minisig",
			files: [
				{ key: "install-sh", file_name: "install.sh", os: "linux", role: "script", kind: "script", target: "any", size: 1, sha256: "c" },
				{ key: "tarball", file_name: "gw-woven.tar.gz", os: "linux", role: "woven", kind: "tarball", target: "x86_64", size: 1, sha256: "d" },
			],
		} as never);
		const { user } = await createToken();
		await user.click(screen.getByText("Other ways to install"));
		expect(screen.getByRole("link", { name: "release page" })).toBeInTheDocument();
		expect(screen.getByText("gw-woven enroll")).toBeInTheDocument();
		await user.click(screen.getByRole("combobox", { name: "Installed from" }));
		await user.click(await screen.findByRole("option", { name: "deb or rpm package" }));
		expect(screen.getByText("/usr/bin/gw-woven enroll")).toBeInTheDocument();
		expect(await screen.findByText(/^sudo sh install\.sh woven --server https:\/\/gw\.test:7443 --ca-sha256 b+$/)).toBeInTheDocument();
		await user.click(screen.getByRole("combobox", { name: "Method" }));
		await user.click(await screen.findByRole("option", { name: "Offline copy" }));
		expect(screen.getByText(/--from-file gw-woven\.tar\.gz --bundle-manifest woven-bundle\.json/)).toBeInTheDocument();
		expect(screen.getByText("SHA-256 d")).toBeInTheDocument();
	});

	it("shows no Linux script command for an IPv6 server address and keeps the ones that work", async () => {
		vi.spyOn(wovenInstallersApi, "list").mockResolvedValue({
			status: "verified",
			version: "1.2.0",
			reason: null,
			manifest_file: "woven-bundle.json",
			signature_file: "woven-bundle.json.minisig",
			files: [
				{ key: "tarball", file_name: "gw-woven.tar.gz", os: "linux", role: "woven", kind: "tarball", target: "x86_64", size: 1, sha256: "d" },
				{ key: "zip", file_name: "gw-woven.zip", os: "windows", role: "woven", kind: "zip", target: "x86_64", size: 1, sha256: "e" },
			],
		} as never);
		vi.spyOn(hostsApi, "all").mockResolvedValue([summary()]);
		vi.spyOn(hostsApi, "createEnrollment").mockResolvedValue(
			enrollment({
				server_url: "https://[2001:db8::1]:7443",
				install: install({ server: { status: "unavailable", commands: null }, release: { status: "unavailable", github: null, gitlab: null } }),
			}),
		);
		const user = userEvent.setup();
		await renderWithApp(<AddHostDialog />);
		await user.click(screen.getByRole("button", { name: "Add host" }));
		await user.click(screen.getByRole("button", { name: "Create token" }));
		await user.click(await screen.findByText("Other ways to install"));

		const note = /Linux install script does not accept an IPv6 server address.*woven\.public_host/;
		expect(await screen.findByText(note)).toBeInTheDocument();
		expect(screen.queryByText(/install\.sh woven/)).not.toBeInTheDocument();
		expect(screen.queryByText(/The script asks for the one-time token/)).not.toBeInTheDocument();
		expect(screen.getByText("gw-woven enroll")).toBeInTheDocument();

		await user.click(screen.getByRole("combobox", { name: "Method" }));
		await user.click(await screen.findByRole("option", { name: "Offline copy" }));
		expect(screen.getByText(note)).toBeInTheDocument();
		expect(screen.getByRole("link", { name: "gw-woven.tar.gz" })).toBeInTheDocument();
		expect(screen.queryByText(/install\.sh woven/)).not.toBeInTheDocument();
		expect(screen.queryByText(/then run the command there/)).not.toBeInTheDocument();

		await user.click(screen.getAllByRole("button", { name: "Windows" }).at(-1) as HTMLElement);
		expect(await screen.findByText(/install\.ps1 -Component woven -Server https:\/\/\[2001:db8::1\]:7443/)).toBeInTheDocument();
		expect(screen.queryByText(note)).not.toBeInTheDocument();
	});

	it("rejects an out of range lifetime", async () => {
		const user = userEvent.setup();
		const create = vi.spyOn(hostsApi, "createEnrollment");
		await renderWithApp(<AddHostDialog />);
		await user.click(screen.getByRole("button", { name: "Add host" }));
		const field = screen.getByLabelText("Token lifetime in minutes");
		await user.clear(field);
		await user.type(field, "5000");
		expect(screen.getByText(/from 1 to 1440/)).toBeInTheDocument();
		expect(screen.getByRole("button", { name: "Create token" })).toBeDisabled();
		expect(create).not.toHaveBeenCalled();
	});
});

describe("PortRangesEditor", () => {
	it("blocks invalid ranges and saves a valid one", async () => {
		const user = userEvent.setup();
		vi.spyOn(hostsApi, "servers").mockResolvedValue([
			{ id: "s1", name: "Alpha", host_id: "h1", ports: { game: 27016, query: 9999, rcon: null, peer: null } } as never,
		]);
		const save = vi.spyOn(hostsApi, "setPortRanges").mockResolvedValue(detail({ port_ranges: "27015-27100" }));
		await renderWithApp(<PortRangesEditor host={detail()} />);
		expect(await screen.findByText("Outside the ranges")).toBeInTheDocument();
		const field = screen.getByLabelText("Port ranges");
		await user.clear(field);
		await user.type(field, "80");
		expect(screen.getByText(/between 1024 and 65535/)).toBeInTheDocument();
		expect(screen.getByRole("button", { name: "Save" })).toBeDisabled();
		await user.clear(field);
		await user.type(field, "27015-27100");
		await user.click(screen.getByRole("button", { name: "Save" }));
		await waitFor(() => expect(save).toHaveBeenCalledWith("h1", "27015-27100"));
	});
});

describe("HostDetailPage", () => {
	function stubDetail(over: Partial<HostDetail> = {}) {
		vi.spyOn(hostsApi, "get").mockResolvedValue(detail(over));
		vi.spyOn(hostsApi, "history").mockResolvedValue({ range: "1h", step_secs: 60, points: [] });
		vi.spyOn(hostsApi, "servers").mockResolvedValue([]);
		vi.spyOn(hostsApi, "permissions").mockResolvedValue({ owner: false, admin: true, verbs: [] });
		vi.spyOn(hostsApi, "grants").mockResolvedValue([]);
	}

	it("shows the version, protocol and uptime and requires confirmation to disable", async () => {
		const user = userEvent.setup();
		stubDetail();
		const disable = vi.spyOn(hostsApi, "disable").mockResolvedValue();
		const { container } = await renderWithApp(<HostDetailPage hostId="h1" />);
		expect(await screen.findByRole("heading", { name: "Box" })).toBeInTheDocument();
		expect(screen.getByText("1.2.0")).toBeInTheDocument();
		expect(screen.getByText("2 h 0 min")).toBeInTheDocument();
		expect(await screen.findByText(/Network in/)).toBeInTheDocument();
		expect(await axeViolations(container)).toEqual([]);

		await user.click(screen.getByRole("button", { name: "Disable" }));
		expect(disable).not.toHaveBeenCalled();
		const dialog = await screen.findByRole("alertdialog");
		await user.click(within(dialog).getByRole("button", { name: "Disable" }));
		await waitFor(() => expect(disable).toHaveBeenCalledWith("h1"));
	});

	it("shows the last connection error on the diagnostics tab", async () => {
		const user = userEvent.setup();
		stubDetail({
			status: "offline",
			metrics: null,
			last_connection_error: { at: "2026-12-19T09:00:00Z", reason: "certificate expired", stage: "certificate" },
		});
		await renderWithApp(<HostDetailPage hostId="h1" />);
		await user.click(await screen.findByRole("tab", { name: "Diagnostics" }));
		expect(await screen.findByText("certificate expired")).toBeInTheDocument();
	});

	it("shows the host's standing warnings and an expiring certificate", async () => {
		stubDetail({
			warnings: [
				{ kind: "isolation_none", message: "Game isolation is off: game servers run as the Woven account" },
				{ kind: "ownership_drift", message: "isolation drift: backups readable by the game account" },
			],
			certificate_expires_at: new Date(Date.now() + 2 * 86_400_000).toISOString(),
		});
		await renderWithApp(<HostDetailPage hostId="h1" />);
		const warnings = await screen.findByRole("region", { name: "Host warnings" });
		expect(within(warnings).getByText("Game isolation is off")).toBeInTheDocument();
		expect(within(warnings).getByText("Ownership drift in the game folders")).toBeInTheDocument();
		expect(within(warnings).getByText("Client certificate expires soon")).toBeInTheDocument();
	});

	it("renders no warnings section for a healthy host", async () => {
		stubDetail({ certificate_expires_at: new Date(Date.now() + 60 * 86_400_000).toISOString() });
		await renderWithApp(<HostDetailPage hostId="h1" />);
		await screen.findByRole("heading", { name: "Box" });
		expect(screen.queryByRole("region", { name: "Host warnings" })).not.toBeInTheDocument();
	});

	it("renames the host with the new name", async () => {
		const user = userEvent.setup();
		stubDetail();
		const rename = vi.spyOn(hostsApi, "rename").mockResolvedValue(detail({ name: "Big box" }));
		await renderWithApp(<HostDetailPage hostId="h1" />);
		await user.click(await screen.findByRole("button", { name: "Rename" }));
		const dialog = await screen.findByRole("dialog", { name: "Rename host" });
		expect(within(dialog).getByRole("button", { name: "Rename" })).toBeDisabled();
		const name = within(dialog).getByLabelText("Name");
		await user.clear(name);
		await user.type(name, "Big box");
		await user.click(within(dialog).getByRole("button", { name: "Rename" }));
		await waitFor(() => expect(rename).toHaveBeenCalledWith("h1", "Big box"));
	});

	it("hides management controls from a viewer without host.manage", async () => {
		stubDetail();
		vi.spyOn(hostsApi, "permissions").mockResolvedValue({ owner: false, admin: false, verbs: ["host.view"] });
		await renderWithApp(<HostDetailPage hostId="h1" />);
		await screen.findByRole("heading", { name: "Box" });
		await waitFor(() => expect(hostsApi.permissions).toHaveBeenCalled());
		expect(screen.queryByRole("button", { name: "Rename" })).not.toBeInTheDocument();
		expect(screen.queryByRole("button", { name: "Disable" })).not.toBeInTheDocument();
		expect(screen.queryByRole("button", { name: "Delete" })).not.toBeInTheDocument();
	});

	it("adds and removes grants for a holder of host.permissions", async () => {
		const user = userEvent.setup();
		stubDetail();
		vi.spyOn(hostsApi, "grants").mockResolvedValue([
			{
				id: "gr1",
				principal_type: "role",
				principal_id: "r1",
				principal_name: "Operator",
				permission: "level:view",
				owner: false,
				created_at: "2026-12-01T00:00:00Z",
			} as never,
		]);
		const remove = vi.spyOn(hostsApi, "removeGrant").mockResolvedValue();
		await renderWithApp(<HostDetailPage hostId="h1" />);
		await user.click(await screen.findByRole("tab", { name: "Permissions" }));
		expect(await screen.findByRole("form", { name: "Add a grant" })).toBeInTheDocument();
		await user.click(await screen.findByRole("button", { name: "Remove grant of role Operator" }));
		await user.click(within(await screen.findByRole("alertdialog")).getByRole("button", { name: "Remove" }));
		await waitFor(() => expect(remove).toHaveBeenCalledWith("gr1"));
	});

	it("explains a missing host", async () => {
		vi.spyOn(hostsApi, "get").mockRejectedValue(Object.assign(new Error("not found"), {}));
		await renderWithApp(<HostDetailPage hostId="nope" />);
		expect(await screen.findByRole("alert")).toBeInTheDocument();
	});
});
