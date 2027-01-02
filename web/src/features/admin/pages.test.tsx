import { screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { ApiError } from "@/lib/api/errors";
import { renderWithApp } from "@/test/renderApp";
import { type JobView, jobsApi } from "./jobs/api";
import { JobsPage } from "./jobs/JobsPage";
import { rolesApi } from "./roles/api";
import { PermissionChecklist } from "./roles/PermissionChecklist";
import { SecurityPage } from "./security/SecurityPage";
import type { SettingsListing } from "./settings/api";
import { adminSettingsApi } from "./settings/api";
import { type UserDetail, type UserSummary, usersApi } from "./users/api";
import { ADMIN_ROLE_ID } from "./users/constants";
import { TokenSecret } from "./users/ServiceAccountTokens";
import { UserDetailPage } from "./users/UserDetailPage";

function user(overrides: Partial<UserSummary> = {}): UserSummary {
	return {
		id: "u2",
		username: "grace",
		display_name: "Grace Hopper",
		email: "grace@example.test",
		email_verified: true,
		kind: "user",
		disabled: false,
		pending: false,
		mfa_enabled: true,
		admin: false,
		roles: [],
		created_at: "2026-12-01T00:00:00Z",
		...overrides,
	} as UserSummary;
}

function detail(overrides: Partial<UserSummary> = {}, manageable = true): UserDetail {
	return { user: user(overrides), manageable } as UserDetail;
}

const ROLES = [
	{ id: ADMIN_ROLE_ID, name: "Admin", description: "", builtin: true, admin: true, require_mfa: false, version: 1, verbs: [] },
	{ id: "viewer", name: "Viewer", description: "", builtin: true, admin: false, require_mfa: false, version: 1, verbs: [] },
];

/** The account page's sections are closed at first. */
async function openSections(): Promise<void> {
	await userEvent.click(await screen.findByRole("button", { name: "Expand all" }));
}

describe("UserDetailPage", () => {
	beforeEach(() => {
		window.sessionStorage.clear();
		vi.spyOn(usersApi, "roles").mockResolvedValue(ROLES);
	});

	it("hides the Admin role choice and Admin-only actions from a non-Admin actor", async () => {
		vi.spyOn(usersApi, "get").mockResolvedValue(detail({ admin: true, roles: [ADMIN_ROLE_ID] }, false));
		await renderWithApp(<UserDetailPage userId="u2" selfId="u1" actorIsAdmin={false} smtpRequired={false} />);
		await openSections();
		expect(await screen.findByText(/you can look at it but not change it/)).toBeInTheDocument();
		expect(screen.queryByRole("button", { name: "Reset password" })).toBeNull();
		expect(screen.queryByRole("button", { name: "Reset MFA" })).toBeNull();
		expect(screen.queryByRole("button", { name: "Disable account" })).toBeNull();
		expect(screen.getByRole("checkbox", { name: /Admin/ })).toBeDisabled();
	});

	it("offers the access actions to an actor who can manage the account, but not disabling oneself", async () => {
		const get = vi.spyOn(usersApi, "get").mockResolvedValue(detail());
		const { unmount } = await renderWithApp(<UserDetailPage userId="u2" selfId="u1" actorIsAdmin smtpRequired={false} />);
		await openSections();
		expect(await screen.findByRole("button", { name: "Reset password" })).toBeInTheDocument();
		expect(screen.getByRole("button", { name: "Reset MFA" })).toBeInTheDocument();
		expect(screen.getByRole("button", { name: "Disable account" })).toBeInTheDocument();
		unmount();
		get.mockResolvedValue(detail({ id: "u1" }));
		await renderWithApp(<UserDetailPage userId="u1" selfId="u1" actorIsAdmin smtpRequired={false} />);
		await screen.findByRole("button", { name: "Reset password" });
		expect(screen.queryByRole("button", { name: "Disable account" })).toBeNull();
	});

	it("assigns a role and shows the server's refusal clearly", async () => {
		vi.spyOn(usersApi, "get").mockResolvedValue(detail());
		const assign = vi
			.spyOn(usersApi, "assignRole")
			.mockRejectedValue(new ApiError(403, "grant_exceeds_actor", "that role has permissions you do not hold", "req-9"));
		await renderWithApp(<UserDetailPage userId="u2" selfId="u1" actorIsAdmin smtpRequired={false} />);
		await openSections();
		await userEvent.click(await screen.findByRole("checkbox", { name: /Viewer/ }));
		await waitFor(() => expect(assign).toHaveBeenCalledWith("u2", "viewer"));
		expect(await screen.findByRole("alert")).toHaveTextContent("that role has permissions you do not hold (request id req-9)");
	});

	it("shows a one-time reset link only after it is requested", async () => {
		vi.spyOn(usersApi, "get").mockResolvedValue(detail());
		vi.spyOn(usersApi, "issueResetLink").mockResolvedValue({
			token: "tok",
			url: "https://gw.test/reset-password#token=tok",
			expires_at: "2026-12-21T00:00:00Z",
		});
		await renderWithApp(<UserDetailPage userId="u2" selfId="u1" actorIsAdmin smtpRequired={false} />);
		await openSections();
		await userEvent.click(await screen.findByRole("button", { name: "Reset password" }));
		const dialog = await screen.findByRole("dialog");
		expect(within(dialog).queryByTestId("reset-link")).toBeNull();
		await userEvent.click(within(dialog).getByRole("button", { name: "Show a link once" }));
		expect(await within(dialog).findByTestId("reset-link")).toHaveTextContent("https://gw.test/reset-password#token=tok");
	});

	it("explains why the emailed reset is unavailable while email is not set up", async () => {
		vi.spyOn(usersApi, "get").mockResolvedValue(detail());
		await renderWithApp(<UserDetailPage userId="u2" selfId="u1" actorIsAdmin smtpRequired />);
		await openSections();
		await userEvent.click(await screen.findByRole("button", { name: "Reset password" }));
		expect(await screen.findByRole("button", { name: "Email a reset link" })).toBeDisabled();
	});
});

describe("TokenSecret", () => {
	const created = {
		token: {},
		value: "gw_exampletokentext",
		warnings: [{ code: "token_full_access", message: "This token can do everything its owner can" }],
	} as never;

	it("shows the warnings and keeps the text until the token is acknowledged", async () => {
		const done = vi.fn();
		await renderWithApp(<TokenSecret created={created} onDone={done} />);
		expect(screen.getByTestId("token-value")).toHaveTextContent("gw_exampletokentext");
		expect(screen.getByRole("alert")).toHaveTextContent("everything its owner can");
		const button = screen.getByRole("button", { name: "Done" });
		expect(button).toBeDisabled();
		await userEvent.click(screen.getByRole("checkbox", { name: /I have copied the token/ }));
		await userEvent.click(button);
		expect(done).toHaveBeenCalledOnce();
	});
});

describe("PermissionChecklist", () => {
	beforeEach(() => {
		vi.spyOn(rolesApi, "catalog").mockResolvedValue({
			verbs: [
				{ verb: "server.start", group: "Servers", description: "Start servers", scopes: [] },
				{ verb: "user.manage", group: "Accounts", description: "Manage accounts", scopes: [] },
			],
			levels: [],
		} as never);
	});

	it("groups verbs and reports toggles", async () => {
		const onChange = vi.fn();
		await renderWithApp(<PermissionChecklist label="Permissions" selected={["server.start"]} onChange={onChange} />);
		const servers = await screen.findByRole("group", { name: "Servers" });
		expect(within(servers).getByRole("checkbox")).toBeChecked();
		await userEvent.click(within(screen.getByRole("group", { name: "Accounts" })).getByRole("checkbox"));
		expect(onChange).toHaveBeenCalledWith(["server.start", "user.manage"]);
	});

	it("locks verbs the editor does not hold", async () => {
		await renderWithApp(<PermissionChecklist label="Permissions" selected={[]} onChange={vi.fn()} editableVerbs={["server.start"]} />);
		const accounts = await screen.findByRole("group", { name: "Accounts" });
		expect(within(accounts).getByRole("checkbox")).toBeDisabled();
		expect(within(screen.getByRole("group", { name: "Servers" })).getByRole("checkbox")).toBeEnabled();
	});
});

describe("SecurityPage", () => {
	function listing(value: boolean): SettingsListing {
		const settings = ["updates", "users_roles", "tokens", "secrets", "hosts"].map((name) => ({
			key: `auth.stepup.${name}`,
			group: "auth",
			value,
			read_only: false,
			read_only_reason: null,
		}));
		return { groups: [{ name: "auth", settings }] } as unknown as SettingsListing;
	}

	it("lists every group and saves a toggle", async () => {
		vi.spyOn(adminSettingsApi, "list").mockResolvedValue(listing(true));
		const save = vi.spyOn(adminSettingsApi, "save").mockResolvedValue();
		await renderWithApp(<SecurityPage />);
		const tokens = await screen.findByRole("switch", { name: "API tokens" });
		expect(screen.getAllByRole("switch")).toHaveLength(5);
		expect(tokens).toBeChecked();
		await userEvent.click(tokens);
		await waitFor(() => expect(save).toHaveBeenCalledWith({ "auth.stepup.tokens": false }));
	});
});

describe("JobsPage", () => {
	function job(overrides: Partial<JobView> = {}): JobView {
		return {
			name: "audit.retention",
			description: "Deletes old events",
			enabled: true,
			schedule: "03:30",
			default_schedule: "03:30",
			overridden: false,
			next_run: "2026-12-21T03:30:00Z",
			running: false,
			last_run: {
				id: "r1",
				job: "audit.retention",
				started_by: null,
				stage: "",
				done: 0,
				total: null,
				counters: {},
				log_lines: 0,
				log_dropped: 0,
				progress_at: null,
				started_at: "2026-12-20T03:30:00Z",
				finished_at: "2026-12-20T03:30:02Z",
				outcome: "success",
				message: "removed 4",
				trigger: "schedule",
			},
			...overrides,
		};
	}

	it("shows the last outcome and duration and runs a job now", async () => {
		const list = vi.spyOn(jobsApi, "list").mockResolvedValue([job()]);
		const run = vi.spyOn(jobsApi, "run").mockResolvedValue("r9");
		const { router } = await renderWithApp(<JobsPage />);
		const card = await screen.findByRole("row", { name: /Audit event cleanup/ });
		expect(card).toHaveTextContent("success");
		expect(card).toHaveTextContent("(2 s)");
		list.mockResolvedValue([
			job({
				last_run: {
					id: "r2",
					job: "audit.retention",
					started_by: null,
					stage: "",
					done: 0,
					total: null,
					counters: {},
					log_lines: 0,
					log_dropped: 0,
					progress_at: null,
					started_at: "2026-12-20T09:00:00Z",
					finished_at: "2026-12-20T09:00:01Z",
					outcome: "failed",
					message: "boom",
					trigger: "manual",
				},
			}),
		]);
		await userEvent.click(within(card).getByRole("button", { name: "Run now for Audit event cleanup" }));
		await waitFor(() => expect(run).toHaveBeenCalledWith("audit.retention"));
		await waitFor(() => expect(router.state.location.pathname).toBe("/admin/jobs/runs/r9"));
		await waitFor(() => expect(screen.getByRole("row", { name: /Audit event cleanup/ })).toHaveTextContent("failed"));
	});

	it("shows the stage of a running job, links its run and searches the list", async () => {
		vi.spyOn(jobsApi, "list").mockResolvedValue([
			job(),
			job({
				name: "steam.sync",
				description: "Reads the server list",
				running: true,
				last_run: {
					...(job().last_run as NonNullable<JobView["last_run"]>),
					id: "r7",
					outcome: "running",
					finished_at: null,
					stage: "Reading servers",
					done: 3,
					total: 12,
				},
			}),
		]);
		await renderWithApp(<JobsPage />);
		const row = await screen.findByRole("row", { name: /Steam sync/ });
		expect(row).toHaveTextContent("Reading servers: 3 of 12");
		expect(within(row).getByRole("progressbar")).toHaveAttribute("value", "3");
		expect(
			within(row)
				.getAllByRole("link")
				.map((link) => link.getAttribute("href")),
		).toEqual(["/admin/jobs/steam.sync", "/admin/jobs/runs/r7"]);
		await userEvent.type(screen.getByRole("searchbox", { name: "Search jobs" }), "server list");
		expect(screen.queryByRole("row", { name: /Audit event cleanup/ })).not.toBeInTheDocument();
		expect(screen.getByRole("row", { name: /Steam sync/ })).toBeInTheDocument();
	});

	it("turns a job off", async () => {
		vi.spyOn(jobsApi, "list").mockResolvedValue([job()]);
		const setEnabled = vi.spyOn(jobsApi, "setEnabled").mockResolvedValue(job({ enabled: false }));
		await renderWithApp(<JobsPage />);
		await userEvent.click(await screen.findByRole("switch", { name: "Audit event cleanup enabled" }));
		await waitFor(() => expect(setEnabled).toHaveBeenCalledWith("audit.retention", false));
	});
});
