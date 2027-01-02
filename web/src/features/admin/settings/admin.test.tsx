import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { renderWithApp } from "@/test/renderApp";
import { fakeSession } from "@/test/session";
import { adminSettingsApi, type SettingEntry, type SettingsListing } from "./api";
import { Banner } from "./Banner";
import { buildSections } from "./groups";
import { SettingsForm } from "./SettingsForm";
import { BottomBanner, TopBanners } from "./ShellBanners";

function entry(key: string, kind: unknown, value: unknown, extra: Partial<SettingEntry> = {}): SettingEntry {
	const group = key.split(".")[0] ?? "";
	return {
		key,
		group,
		description: `About ${key}`,
		kind,
		value,
		default: value,
		source: "default",
		sensitive: false,
		restart_required: false,
		required_verb: null,
		admin_only: false,
		forced_by: null,
		read_only: false,
		read_only_reason: null,
		...extra,
	} as unknown as SettingEntry;
}

const BANNER_OFF = { enabled: false, level: "info", markdown: "" };

function listing(): SettingsListing {
	const settings = [
		entry("auth.sso_only", { type: "bool" }, false),
		entry("auth.registration_enabled", { type: "bool" }, false),
		entry("net.allowed_private_hosts", { type: "list", max_items: 4, item_max_len: 10 }, []),
		entry("files.max_upload_bytes", { type: "int", min: 1, max: 100 }, 10),
		entry("jobs.forced", { type: "int", min: 1, max: 100 }, 5, {
			read_only: true,
			forced_by: "GW_SETTING__JOBS__FORCED",
			read_only_reason: "set by the environment variable GW_SETTING__JOBS__FORCED",
		}),
		entry("commands.retention_days", { type: "int", min: 1, max: 365 }, 30),
		entry("smtp.host", { type: "string", max_len: 10 }, ""),
		entry("ui.banner_top", { type: "json", max_len: 100 }, BANNER_OFF),
		entry("ui.banner_bottom", { type: "json", max_len: 100 }, BANNER_OFF),
	];
	return { groups: [{ name: "all", settings }] } as unknown as SettingsListing;
}

describe("buildSections", () => {
	it("separates danger, banner and retention settings and leaves SMTP to its own page", () => {
		const { sections, danger, banners } = buildSections(listing());
		expect(danger.map((e) => e.key)).toEqual(["auth.sso_only", "auth.registration_enabled", "net.allowed_private_hosts"]);
		expect(banners.map((e) => e.key)).toEqual(["ui.banner_top", "ui.banner_bottom"]);
		const byTitle = Object.fromEntries(sections.map((s) => [s.title, s.entries.map((e) => e.key)]));
		expect(byTitle["Data retention"]).toEqual(["commands.retention_days"]);
		expect(byTitle.Files).toEqual(["files.max_upload_bytes"]);
		expect(Object.values(byTitle).flat()).not.toContain("smtp.host");
		expect(Object.values(byTitle).flat()).not.toContain("auth.sso_only");
	});
});

describe("Banner", () => {
	it("renders hostile markup as inert text and exposes a labeled region", () => {
		render(<Banner label="Announcement" level="warning" markdown={'hello <img src=x onerror="alert(1)"> **bold**'} />);
		const region = screen.getByRole("region", { name: "Announcement" });
		expect(region.querySelector("img")).toBeNull();
		expect(region.querySelector("[onerror]")).toBeNull();
		expect(region).toHaveTextContent("hello");
		expect(region.querySelector("strong")).toHaveTextContent("bold");
	});

	it("can be dismissed for the session only at info level", async () => {
		window.sessionStorage.clear();
		const { unmount } = render(<Banner label="Notice" level="info" markdown="Hi" dismissKey="top" />);
		await userEvent.click(screen.getByRole("button", { name: "Dismiss notice" }));
		expect(screen.queryByRole("region", { name: "Notice" })).toBeNull();
		unmount();
		render(<Banner label="Notice" level="info" markdown="Hi" dismissKey="top" />);
		expect(screen.queryByRole("region", { name: "Notice" })).toBeNull();
		render(<Banner label="Alert" level="error" markdown="Hi" dismissKey="top" />);
		expect(screen.getByRole("region", { name: "Alert" })).toBeInTheDocument();
		expect(screen.queryByRole("button", { name: /dismiss alert/i })).toBeNull();
	});
});

describe("shell banners", () => {
	function withClient(ui: React.ReactNode) {
		const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
		return render(<QueryClientProvider client={client}>{ui}</QueryClientProvider>);
	}

	it("show the proxy notice to admins only when the server flags it", async () => {
		await renderWithApp(<TopBanners session={fakeSession({ admin: true, proxyMisconfigured: true })} />);
		expect(await screen.findByRole("region", { name: "Reverse proxy" })).toHaveTextContent("trusted_proxies");
	});

	it("show nothing for an account without notices", async () => {
		await renderWithApp(<TopBanners session={fakeSession()} />);
		expect(screen.queryByRole("region")).toBeNull();
	});

	it("show the configured bottom banner", () => {
		withClient(<BottomBanner session={fakeSession({ banners: { top: null, bottom: { enabled: true, level: "info", markdown: "Closing soon" } } })} />);
		expect(screen.getByRole("region", { name: "Notice" })).toHaveTextContent("Closing soon");
	});

	it("show the email setup notice with a link to the email page", async () => {
		await renderWithApp(<TopBanners session={fakeSession({ admin: true, smtpRequired: true })} />);
		expect(await screen.findByRole("region", { name: "Email setup" })).toHaveTextContent(
			"Email is not set up - invitations and password reset are disabled",
		);
	});
});

describe("SettingsForm", () => {
	beforeEach(() => {
		window.sessionStorage.clear();
		vi.spyOn(adminSettingsApi, "list").mockResolvedValue(listing());
	});

	async function renderOpen(): Promise<void> {
		await renderWithApp(<SettingsForm />);
		await userEvent.click(await screen.findByRole("button", { name: "Expand all" }));
	}

	const filterBox = () => screen.findByRole("searchbox", { name: "Filter this page" });

	it("starts with every section closed and keeps what was opened", async () => {
		const { unmount } = await renderWithApp(<SettingsForm />);
		const files = await screen.findByRole("button", { name: "Files" });
		expect(files).toHaveAttribute("aria-expanded", "false");
		expect(screen.queryByRole("spinbutton", { name: "Largest upload (bytes)" })).toBeNull();
		await userEvent.click(files);
		expect(screen.getByRole("spinbutton", { name: "Largest upload (bytes)" })).toBeInTheDocument();
		unmount();
		await renderWithApp(<SettingsForm />);
		expect(await screen.findByRole("button", { name: "Files" })).toHaveAttribute("aria-expanded", "true");
		await userEvent.click(screen.getByRole("button", { name: "Collapse all" }));
		expect(screen.getByRole("button", { name: "Files" })).toHaveAttribute("aria-expanded", "false");
	});

	it.each(["files.max_upload", "largest UPLOAD", "about files", "upload 10"])("shows a field of a closed section for %s", async (text) => {
		await renderWithApp(<SettingsForm />);
		await userEvent.type(await filterBox(), text);
		expect(screen.getByRole("spinbutton", { name: "Largest upload (bytes)" })).toBeInTheDocument();
		expect(screen.queryByRole("region", { name: "Authentication" })).toBeNull();
		expect(screen.queryByRole("spinbutton", { name: "Finished activity history (days)" })).toBeNull();
		expect(screen.getAllByRole("status")[0]).toHaveTextContent("1 match");
		await userEvent.clear(await filterBox());
		expect(screen.getByRole("button", { name: "Files" })).toHaveAttribute("aria-expanded", "false");
	});

	it("never finds a setting by a secret value, stored or typed", async () => {
		const settings = [entry("net.proxy_password", { type: "string", max_len: 40 }, "storedvalue", { sensitive: true })];
		vi.spyOn(adminSettingsApi, "list").mockResolvedValue({ groups: [{ name: "all", settings }] } as unknown as SettingsListing);
		await renderOpen();
		await userEvent.type(screen.getByLabelText("Proxy password", { selector: "input" }), "typedvalue");
		const box = await filterBox();
		for (const text of ["storedvalue", "typedvalue"]) {
			await userEvent.clear(box);
			await userEvent.type(box, text);
			expect(screen.getAllByRole("status")[0]).toHaveTextContent("No matches");
		}
	});

	it("opens a closed section for a refused save and focuses the field", async () => {
		const { SettingsRejected } = await import("./api");
		const { ApiError } = await import("@/lib/api/errors");
		vi.spyOn(adminSettingsApi, "save").mockRejectedValue(
			new SettingsRejected(new ApiError(400, "validation", "refused", "r1"), { "files.max_upload_bytes": "must be between 1 and 100" }),
		);
		await renderOpen();
		const field = screen.getByRole("spinbutton", { name: "Largest upload (bytes)" });
		await userEvent.clear(field);
		await userEvent.type(field, "500");
		await userEvent.click(screen.getByRole("button", { name: "Collapse all" }));
		expect(screen.getByText("Unsaved changes, 1 hidden")).toBeInTheDocument();
		await userEvent.type(await filterBox(), "retention");
		await userEvent.click(screen.getByRole("button", { name: "Save changes" }));
		await waitFor(() => expect(field).toHaveFocus());
		expect(screen.getByRole("button", { name: "Files" })).toHaveAttribute("aria-expanded", "true");
	});

	it("keeps the danger zone open while it holds changes that are not applied", async () => {
		await renderWithApp(<SettingsForm />);
		const zone = await screen.findByRole("button", { name: "Danger zone" });
		await userEvent.click(zone);
		await userEvent.click(screen.getByRole("switch", { name: "Sign in with a provider only" }));
		await userEvent.click(zone);
		expect(zone).toHaveAttribute("aria-expanded", "true");
		await userEvent.type(await filterBox(), "upload");
		expect(screen.getByRole("switch", { name: "Sign in with a provider only" })).toBeInTheDocument();
	});

	it("disables an environment-forced setting and explains why", async () => {
		await renderOpen();
		const field = await screen.findByLabelText("Forced");
		expect(field).toBeDisabled();
		expect(screen.getByText(/set by the environment variable GW_SETTING__JOBS__FORCED/)).toBeInTheDocument();
	});

	it("saves only the changed regular settings", async () => {
		const save = vi.spyOn(adminSettingsApi, "save").mockResolvedValue();
		await renderOpen();
		const field = await screen.findByLabelText("Largest upload (bytes)");
		await userEvent.clear(field);
		await userEvent.type(field, "42");
		await userEvent.click(screen.getByRole("button", { name: "Save changes" }));
		await waitFor(() => expect(save).toHaveBeenCalledWith({ "files.max_upload_bytes": 42 }));
	});

	it("asks for confirmation with the lockout warning before enabling SSO-only", async () => {
		const save = vi.spyOn(adminSettingsApi, "save").mockResolvedValue();
		await renderOpen();
		await userEvent.click(await screen.findByRole("switch", { name: "Sign in with a provider only" }));
		await userEvent.click(screen.getByRole("button", { name: "Apply danger zone changes" }));
		const dialog = await screen.findByRole("alertdialog");
		expect(dialog).toHaveTextContent("/login?local=1");
		expect(save).not.toHaveBeenCalled();
		await userEvent.click(screen.getByRole("button", { name: "Apply changes" }));
		await waitFor(() => expect(save).toHaveBeenCalledWith({ "auth.sso_only": true }));
	});

	it("shows the reason per key when a save is refused", async () => {
		const { SettingsRejected } = await import("./api");
		const { ApiError } = await import("@/lib/api/errors");
		vi.spyOn(adminSettingsApi, "save").mockRejectedValue(
			new SettingsRejected(new ApiError(400, "validation", "files.max_upload_bytes must be between 1 and 100", "r1"), {
				"files.max_upload_bytes": "must be between 1 and 100",
			}),
		);
		await renderOpen();
		const field = await screen.findByLabelText("Largest upload (bytes)");
		await userEvent.clear(field);
		await userEvent.type(field, "500");
		await userEvent.click(screen.getByRole("button", { name: "Save changes" }));
		expect(await screen.findByText("must be between 1 and 100")).toBeInTheDocument();
	});
});
