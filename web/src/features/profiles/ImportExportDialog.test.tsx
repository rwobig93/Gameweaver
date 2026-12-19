import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { Button } from "@/components/ui";
import { type PortableReport, profilesApi } from "./api";
import { ImportExportDialog } from "./ImportExportDialog";

function report(dryRun: boolean): PortableReport {
	return {
		dry_run: dryRun,
		kind: "profile",
		origin: null,
		review_required: false,
		issues: [],
		diff: [{ change: "changed", section: "items", key: "server.properties: [] motd" }],
		report: { dry_run: dryRun, new: [], updated: [], unchanged: [], rejected: [] },
		shared_profile: { game_slug: "minecraft-java", id: dryRun ? null : "p1", name: "Creative" },
	};
}

function renderDialog(onImported = vi.fn()) {
	render(
		<QueryClientProvider client={new QueryClient()}>
			<ImportExportDialog subject="profile" trigger={<Button>Import</Button>} onImported={onImported} />
		</QueryClientProvider>,
	);
	return onImported;
}

describe("ImportExportDialog", () => {
	afterEach(() => vi.restoreAllMocks());

	it("previews the document with a dry run and writes only after Apply", async () => {
		const run = vi.spyOn(profilesApi, "importDocument").mockImplementation(async (_bytes, dryRun) => report(dryRun));
		const onImported = renderDialog();
		await userEvent.click(screen.getByRole("button", { name: "Import" }));
		expect(screen.getByRole("button", { name: "Apply import" })).toBeDisabled();

		await userEvent.upload(
			screen.getByLabelText("Document file"),
			new File(['{"kind":"gameweaver-profile"}'], "profile.json", { type: "application/json" }),
		);
		const preview = await screen.findByRole("region", { name: "Import report" });
		expect(run).toHaveBeenCalledTimes(1);
		expect(run.mock.calls[0]?.[1]).toBe(true);
		expect(preview).toHaveTextContent("Preview, nothing written");
		expect(preview).toHaveTextContent("server.properties: [] motd");
		expect(preview).toHaveTextContent("Creative for minecraft-java");

		await userEvent.click(screen.getByRole("button", { name: "Apply import" }));
		expect(await screen.findByText("Imported")).toBeInTheDocument();
		expect(run.mock.calls[1]?.[1]).toBe(false);
		expect(onImported).toHaveBeenCalledTimes(1);
	});

	it("shows the server's refusal and keeps Apply off", async () => {
		const { ApiError } = await import("@/lib/api/errors");
		vi.spyOn(profilesApi, "importDocument").mockRejectedValue(new ApiError(400, "validation", "the document is not a profile", "req-1"));
		renderDialog();
		await userEvent.click(screen.getByRole("button", { name: "Import" }));
		await userEvent.upload(screen.getByLabelText("Document file"), new File(["{}"], "x.json"));
		expect(await screen.findByRole("alert")).toHaveTextContent("the document is not a profile");
		expect(screen.getByRole("button", { name: "Apply import" })).toBeDisabled();
	});
});
