import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { Toaster } from "@/components/ui";
import { ApiError } from "@/lib/api/errors";
import { gamesApi, type VersionCheck } from "./api";
import { VersionCheckForm } from "./VersionCheckForm";

const CHECK: VersionCheck = {
	enabled: true,
	has_server: true,
	auto_fetch: true,
	allowed_download_hosts: ["www.example.com"],
	config: {
		url: "https://www.example.com/v",
		version_selector: "$.v",
		version_pattern: "game-{version}.zip",
		os_names: { windows: "win", linux: "linux" },
		download_url_selector: null,
		hash_selector: null,
		hash_algo: "sha256",
		follow: { url_selector: null, url_template: "https://www.example.com/{version}/builds" },
		values: { build: "$[?@.channel=='STABLE'].id" },
		version_template: "{version}-{build}",
		download_url_template: "https://www.example.com/{version}/{build}/{os}",
		file_name_template: "game-{version}.tar.gz",
		hash_file: { url_template: "https://www.example.com/{version}/sha256sums" },
	},
	last_checked_at: null,
	last_error: "",
	updated_at: "2026-01-01T00:00:00Z",
};

async function renderForm(check: VersionCheck = CHECK) {
	vi.spyOn(gamesApi, "versionCheck").mockResolvedValue(check);
	const save = vi.spyOn(gamesApi, "saveVersionCheck").mockResolvedValue(CHECK);
	render(
		<QueryClientProvider client={new QueryClient()}>
			<Toaster>
				<VersionCheckForm gameId="g1" />
			</Toaster>
		</QueryClientProvider>,
	);
	return { save, submit: await screen.findByRole("button", { name: "Save version check" }) };
}

describe("VersionCheckForm", () => {
	afterEach(() => vi.restoreAllMocks());

	it("saves everything it loaded unchanged", async () => {
		const { save, submit } = await renderForm();
		await userEvent.click(submit);
		await waitFor(() => expect(save).toHaveBeenCalled());
		expect(save.mock.calls[0]?.[1].config).toEqual(CHECK.config);
	});

	it("sends an unfinished line of the values so the server can refuse it", async () => {
		const { save, submit } = await renderForm();
		await userEvent.type(screen.getByLabelText("More values"), "\nloader");
		await userEvent.click(submit);
		await waitFor(() => expect(save).toHaveBeenCalled());
		expect(save.mock.calls[0]?.[1].config.values).toEqual({ ...CHECK.config.values, loader: "" });
	});

	it("opens Advanced when one of its fields has a value", async () => {
		await renderForm();
		expect(screen.getByRole("button", { name: "Advanced" })).toHaveAttribute("aria-expanded", "true");
	});

	it("keeps Advanced closed without values and opens it for a refused field", async () => {
		const config = { url: "https://www.example.com/v", version_selector: ".", hash_algo: "sha256" as const };
		const { save, submit } = await renderForm({ ...CHECK, auto_fetch: false, config: config as VersionCheck["config"] });
		const advanced = screen.getByRole("button", { name: "Advanced" });
		expect(advanced).toHaveAttribute("aria-expanded", "false");
		save.mockRejectedValue(new ApiError(400, "validation", "config.hash_selector: not a JSONPath", "r1"));
		await userEvent.click(submit);
		await waitFor(() => expect(advanced).toHaveAttribute("aria-expanded", "true"));
		expect(screen.getByLabelText("Hash selector")).toHaveAccessibleDescription(/not a JSONPath/);
	});

	it("says that a game without a server is not checked", async () => {
		await renderForm({ ...CHECK, has_server: false });
		expect(screen.getByRole("note")).toHaveTextContent("Checked once the game has a server");
	});

	it.each([
		{ enabled: true, has_server: true },
		{ enabled: false, has_server: false },
	])("says nothing with %o", async (state) => {
		await renderForm({ ...CHECK, ...state });
		expect(screen.queryByText("Checked once the game has a server")).not.toBeInTheDocument();
	});
});
