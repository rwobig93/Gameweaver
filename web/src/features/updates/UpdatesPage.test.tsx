import { screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { renderWithApp } from "@/test/renderApp";
import { type UpdateStatus, updatesApi } from "./api";
import { UpdatesPage } from "./UpdatesPage";
import { WovenAutoRolloutStatus, wovenAutoRolloutApi } from "./WovenAutoRolloutStatus";
import { WovenBundleStatus, wovenBundleApi } from "./WovenBundleStatus";

const GITHUB = "https://github.com/example/gameweaver/releases/latest/download/manifest-github.json";
const GITLAB = "https://gitlab.example.test/api/v4/projects/7/packages/generic/gameweaver-latest/stable/manifest.json";

async function renderCheck(check: Partial<UpdateStatus["check"]>) {
	vi.spyOn(updatesApi, "status").mockResolvedValue({
		current_version: "1.3.0",
		install_kind: "tarball",
		maintenance: false,
		maintenance_reason: null,
		self_update: { available: true, code: null, message: null },
		check: {
			enabled: true,
			result: "up_to_date",
			checked_at: "2026-12-25T10:00:00Z",
			error: null,
			source: null,
			fallback_reason: null,
			latest: { version: "1.3.0", released_at: "2026-12-20T10:00:00Z", notes_url: null },
			update_available: false,
			previously_failed: false,
			...check,
		},
		precheck: { db_kind: "sqlite", ack_required: false, code: null, problem: null },
		attempt: null,
		rollback: { mode: "none", reason: null, to_version: null, db_window_ends_at: null },
		restores: [],
		failed_versions: [],
	});
	await renderWithApp(<UpdatesPage />);
	await userEvent.click(await screen.findByRole("button", { name: "Expand all" }));
}

describe("UpdatesPage", () => {
	it("names the default address that answered, without a note", async () => {
		await renderCheck({ source: { kind: "default", url: GITHUB } });
		expect(screen.getByText("Answered by")).toBeInTheDocument();
		expect(screen.getByText("github.com (the default address)")).toBeInTheDocument();
		expect(screen.queryByText(/fallback/)).not.toBeInTheDocument();
	});

	it("says that the fallback answered and why the default address did not", async () => {
		await renderCheck({ source: { kind: "fallback", url: GITLAB }, fallback_reason: `${GITHUB} answered 404` });
		expect(screen.getByText("gitlab.example.test (the fallback address)")).toBeInTheDocument();
		expect(screen.getByText(`The default address gave no usable answer, so the fallback address was asked: ${GITHUB} answered 404`)).toBeInTheDocument();
		expect(screen.queryByRole("note")).not.toBeInTheDocument();
	});

	it("names an address set by an administrator", async () => {
		await renderCheck({ source: { kind: "setting", url: "https://mirror.example.test:8443/manifest.json" } });
		expect(screen.getByText("mirror.example.test:8443 (the address in updates.manifest_url)")).toBeInTheDocument();
	});

	it.each([
		"the signature does not match the manifest",
		`${GITHUB}: the response is larger than 65536 bytes`,
		`${GITHUB}: the destination is a private address`,
	])("words a refusal so that it fits: %s", async (error) => {
		await renderCheck({ result: "refused", error, source: { kind: "default", url: GITHUB } });
		const note = screen.getByRole("note");
		expect(note).toHaveTextContent(`A security rule stopped the last check, and nothing from it is used: ${error}`);
		expect(note).not.toHaveTextContent(/verification/);
	});

	it("shows both reasons and no source when no address answered", async () => {
		const error = `${GITHUB}: the request timed out; the fallback gave no answer either: ${GITLAB} answered 503`;
		await renderCheck({ result: "failed", error });
		expect(screen.getByRole("note")).toHaveTextContent(`The last check got no usable answer: ${error}`);
		expect(screen.queryByText("Answered by")).not.toBeInTheDocument();
	});
});

const BASE: UpdateStatus = {
	current_version: "1.3.0",
	install_kind: "tarball",
	maintenance: false,
	maintenance_reason: null,
	self_update: { available: true, code: null, message: null },
	check: {
		enabled: true,
		result: "up_to_date",
		checked_at: null,
		error: null,
		source: null,
		fallback_reason: null,
		latest: null,
		update_available: false,
		previously_failed: false,
	},
	precheck: { db_kind: "sqlite", ack_required: false, code: null, problem: null },
	attempt: null,
	rollback: { mode: "none", reason: null, to_version: null, db_window_ends_at: null },
	restores: [],
	failed_versions: [],
};

describe("UpdatesPage sections that matter", () => {
	beforeEach(() => window.sessionStorage.clear());
	afterEach(() => vi.restoreAllMocks());

	it("leaves the progress open when the run ends, until it is closed", async () => {
		const attempt = {
			action: "apply",
			from: "1.3.0",
			to: "1.4.0",
			phase: "download",
			terminal: false,
			outcome: null,
			reason: null,
			db_snapshot: true,
			db_restored: null,
			ack_no_db_rollback: null,
			actor: null,
			source: "service",
			started_at: "2026-12-20T10:00:00Z",
			log: [{ at: "2026-12-20T10:00:01Z", message: "downloading" }],
		} as NonNullable<UpdateStatus["attempt"]>;
		const status = vi.spyOn(updatesApi, "status").mockResolvedValue({ ...BASE, attempt });
		const { client } = await renderWithApp(<UpdatesPage />);
		await screen.findByRole("region", { name: "Update progress" });
		await userEvent.click(screen.getByRole("button", { name: "Collapse all" }));
		status.mockResolvedValue({ ...BASE, attempt: { ...attempt, terminal: true, phase: "confirmed", outcome: "succeeded" } });
		await client.refetchQueries();
		expect(await screen.findByText("succeeded")).toBeVisible();
		const toggle = screen.getByRole("button", { name: "Update progress" });
		expect(toggle).toHaveAttribute("aria-expanded", "true");
		expect(screen.getByRole("log", { name: "Update log" })).toBeVisible();
		await userEvent.click(toggle);
		expect(toggle).toHaveAttribute("aria-expanded", "false");
	});

	it("shows what needs attention without a section being opened", async () => {
		vi.spyOn(updatesApi, "status").mockResolvedValue({
			...BASE,
			restores: [
				{
					id: "n1",
					restored_at: "2026-12-20T10:00:00Z",
					carried_over: 1,
					sessions_revoked: 2,
					tokens_revoked: 3,
					from_version: "1.4.0",
					to_version: "1.3.0",
					source: "rollback",
					undone: [],
				},
			],
		});
		vi.spyOn(wovenBundleApi, "status").mockResolvedValue({
			source: "server",
			release_fallback: true,
			status: "invalid",
			expected_version: "1.3.0",
			version: "1.3.0",
			artifacts: [],
			location: null,
			verified_at: null,
			warnings: [],
			reason: null,
			fallback_hosts: 2,
			fallback_reason: "bundle_invalid",
		} as never);
		vi.spyOn(wovenAutoRolloutApi, "get").mockResolvedValue({
			enabled: true,
			source: "server",
			version: "1.3.0",
			batch_size: 5,
			settle_delay_secs: 600,
			preview: [],
			rollout: { state: "paused", version: "1.3.0", pause_reason: "a host failed", settle_until: "2026-12-20T10:00:00Z", hosts: [] },
		} as never);
		await renderWithApp(
			<UpdatesPage>
				<WovenBundleStatus />
				<WovenAutoRolloutStatus />
			</UpdatesPage>,
		);
		const restored = await screen.findByRole("region", { name: "Database restored" });
		expect(within(restored).getByRole("button", { name: "Dismiss" })).toBeVisible();
		await waitFor(() => expect(screen.getByText(/Release fallback in use for 2 hosts/)).toBeVisible());
		await waitFor(() => expect(screen.getByText("a host failed")).toBeVisible());
		expect(screen.getByRole("button", { name: "This server" })).toHaveAttribute("aria-expanded", "false");
	});
});
