import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { gamesApi, type VersionCheckSetup } from "./api";
import { VersionCheckTester } from "./VersionCheckTester";

const SETUP: VersionCheckSetup = {
	enabled: true,
	allowed_download_hosts: ["piston-data.mojang.com"],
	config: { url: "https://launchermeta.mojang.com/mc/game/version_manifest_v2.json", version_selector: "$.latest.release", hash_algo: "sha1" },
};

function renderTester(setup: VersionCheckSetup | null) {
	render(
		<QueryClientProvider client={new QueryClient()}>
			<VersionCheckTester gameId="g1" setup={setup} />
		</QueryClientProvider>,
	);
}

describe("VersionCheckTester", () => {
	afterEach(() => vi.restoreAllMocks());

	it("shows the version, download and hash the selectors extracted", async () => {
		const test = vi.spyOn(gamesApi, "testVersionCheck").mockResolvedValue({
			version: "1.21.4",
			download_url: "https://piston-data.mojang.com/v1/objects/abc/server.jar",
			hash: "c".repeat(40),
			file_name: null,
			follow_url: null,
			systems: [],
			errors: [],
		});
		renderTester(SETUP);
		await userEvent.click(screen.getByRole("button", { name: "Test the check" }));
		const result = await screen.findByRole("region", { name: "Check result" });
		expect(test).toHaveBeenCalledWith("g1", SETUP);
		expect(result).toHaveTextContent("1.21.4");
		expect(result).toHaveTextContent("server.jar");
	});

	it("shows the download of each system", async () => {
		const system = (os: string) => ({ os, download_url: `https://example.com/${os}.zip`, file_name: `${os}.zip`, hash: null });
		vi.spyOn(gamesApi, "testVersionCheck").mockResolvedValue({
			version: "1",
			download_url: null,
			hash: null,
			file_name: null,
			follow_url: null,
			systems: [system("windows"), system("linux")],
			errors: [],
		});
		renderTester(SETUP);
		await userEvent.click(screen.getByRole("button", { name: "Test the check" }));
		expect(await screen.findByText("Download URL for Windows")).toBeInTheDocument();
		expect(screen.getByText("https://example.com/linux.zip")).toBeInTheDocument();
	});

	it("lists what went wrong per selector", async () => {
		vi.spyOn(gamesApi, "testVersionCheck").mockResolvedValue({
			version: null,
			download_url: null,
			hash: null,
			file_name: null,
			follow_url: null,
			systems: [],
			errors: ["version_selector: nothing matched"],
		});
		renderTester(SETUP);
		await userEvent.click(screen.getByRole("button", { name: "Test the check" }));
		expect(await screen.findByRole("alert")).toHaveTextContent("nothing matched");
	});

	it("cannot run before the form holds a URL and a version selector", () => {
		renderTester(null);
		expect(screen.getByRole("button", { name: "Test the check" })).toBeDisabled();
	});
});
