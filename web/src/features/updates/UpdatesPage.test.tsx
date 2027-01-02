import { screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { renderWithApp } from "@/test/renderApp";
import { type UpdateStatus, updatesApi } from "./api";
import { UpdatesPage } from "./UpdatesPage";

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
