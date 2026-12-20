import { screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { type WovenInstallers, WovenInstallersApi, WovenInstallFromServer, wovenInstallersApi } from "@/features/hosts/WovenInstallFromServer";
import { renderWithApp } from "@/test/renderApp";
import { type WovenBundle, WovenBundleStatus, wovenBundleApi } from "./WovenBundleStatus";

const LINUX = "x86_64-unknown-linux-musl";
const CA = "ab".repeat(32);

function bundle(over: Partial<WovenBundle> = {}): WovenBundle {
	return {
		source: "server",
		release_fallback: false,
		status: "verified",
		expected_version: "1.3.0",
		version: "1.3.0",
		artifacts: [{ key: "install-sh", file_name: "install.sh", size: 2048, sha256: "cd".repeat(32) }],
		location: { source: "install_kind", install_kind: "tarball", path: "/opt/gameweaver/share/woven-bundle" },
		verified_at: "2026-12-20T10:00:00Z",
		warnings: [],
		fallback_hosts: 0,
		...over,
	} as WovenBundle;
}

function installers(over: Partial<WovenInstallers> = {}): WovenInstallers {
	return {
		status: "verified",
		version: "1.3.0",
		manifest_file: "woven-bundle.json",
		signature_file: "woven-bundle.json.minisig2",
		files: [
			{ key: "install-sh", role: "install_script", os: "linux", file_name: "install.sh", size: 2048, sha256: "11".repeat(32) },
			{
				key: `woven-tarball-${LINUX}`,
				role: "woven",
				os: "linux",
				kind: "tarball",
				target: LINUX,
				file_name: "woven.tar.gz",
				size: 4096,
				sha256: "22".repeat(32),
			},
			{ key: `woven-deb-${LINUX}`, role: "woven", os: "linux", kind: "deb", target: LINUX, file_name: "woven.deb", size: 4096, sha256: "33".repeat(32) },
			{ key: `verifier-${LINUX}`, role: "verifier", os: "linux", target: LINUX, file_name: "gw-verify", size: 1024, sha256: "44".repeat(32) },
		],
		...over,
	} as WovenInstallers;
}

describe("WovenBundleStatus", () => {
	it("shows the bundle, the source and its files", async () => {
		vi.spyOn(wovenBundleApi, "status").mockResolvedValue(bundle());
		await renderWithApp(<WovenBundleStatus />);
		expect(await screen.findByText("bundle verified")).toBeInTheDocument();
		expect(screen.getByText(/the Woven bundled with this server \(1\.3\.0\)/)).toBeInTheDocument();
		expect(screen.getByText(/Release fallback .* is off/)).toBeInTheDocument();
		expect(screen.queryByRole("status")).not.toBeInTheDocument();
	});

	it("warns while hosts use the release fallback", async () => {
		vi.spyOn(wovenBundleApi, "status").mockResolvedValue(
			bundle({ status: "invalid", reason: "a listed file does not match", release_fallback: true, fallback_hosts: 2, fallback_reason: "bundle_invalid" }),
		);
		await renderWithApp(<WovenBundleStatus />);
		expect(await screen.findByRole("status")).toHaveTextContent("Release fallback in use for 2 hosts: bundle_invalid");
		expect(screen.getByText("bundle invalid")).toBeInTheDocument();
	});
});

describe("WovenInstallFromServer", () => {
	it("gives the script command without the token and download links", async () => {
		vi.spyOn(wovenInstallersApi, "list").mockResolvedValue(installers());
		await renderWithApp(<WovenInstallFromServer os="linux" serverUrl="https://gw.example.test:7443" caSha256={CA} />);
		expect(await screen.findByText(`sudo sh install.sh woven --server https://gw.example.test:7443 --ca-sha256 ${CA}`)).toBeInTheDocument();
		expect(screen.getByRole("link", { name: "install.sh" })).toHaveAttribute("href", WovenInstallersApi.href("install-sh"));
		expect(screen.getByRole("link", { name: "woven-bundle.json.minisig2" })).toHaveAttribute(
			"href",
			"/api/v1/hosts/woven-installers/woven-bundle.json.minisig2",
		);
		expect(screen.getByText(/No minisign is needed/)).toBeInTheDocument();
	});

	it("lists the offline files with their checker and hash", async () => {
		const user = userEvent.setup();
		vi.spyOn(wovenInstallersApi, "list").mockResolvedValue(installers());
		await renderWithApp(<WovenInstallFromServer os="linux" serverUrl="https://gw.example.test:7443" caSha256={CA} />);
		await user.click(await screen.findByRole("combobox", { name: "Method" }));
		await user.click(await screen.findByRole("option", { name: "Offline copy" }));
		expect(await screen.findByRole("link", { name: "woven.tar.gz" })).toBeInTheDocument();
		expect(screen.getByRole("link", { name: "gw-verify" })).toBeInTheDocument();
		expect(screen.getByText(`SHA-256 ${"22".repeat(32)}`)).toBeInTheDocument();
		expect(screen.getByText(/--from-file woven.tar.gz --bundle-manifest woven-bundle.json/)).toBeInTheDocument();
	});

	it("is unavailable with the reason when the bundle is not verified", async () => {
		vi.spyOn(wovenInstallersApi, "list").mockResolvedValue(installers({ status: "missing", reason: "no bundle folder", files: [] }));
		await renderWithApp(<WovenInstallFromServer os="windows" serverUrl="https://gw.example.test:7443" caSha256={CA} />);
		expect(await screen.findByText(/Not available: the Woven bundle of this server is missing \(no bundle folder\)/)).toBeInTheDocument();
		expect(screen.queryByRole("link")).not.toBeInTheDocument();
	});
});
