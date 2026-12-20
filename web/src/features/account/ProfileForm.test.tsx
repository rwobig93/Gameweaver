import { screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { sessionClient } from "@/features/shell/session";
import { ApiError } from "@/lib/api/errors";
import { renderWithApp } from "@/test/renderApp";
import { accountApi } from "./api";
import { displayNameProblem } from "./displayName";
import { ProfileForm } from "./ProfileForm";

const user = {
	id: "u1",
	username: "ada",
	display_name: "Ada",
	email: "ada@example.test",
	email_verified: true,
} as never;

beforeEach(() => {
	vi.spyOn(accountApi, "preferences").mockResolvedValue({ avatar_etag: null, custom_themes: [] } as never);
});

afterEach(() => {
	vi.restoreAllMocks();
});

describe("displayNameProblem", () => {
	it("accepts ordinary names and refuses empty, long and control characters", () => {
		expect(displayNameProblem("Ada Lovelace")).toBeNull();
		expect(displayNameProblem("  ")).toBe("Enter a name");
		expect(displayNameProblem("x".repeat(65))).toMatch(/at most 64/);
		expect(displayNameProblem("a\nb")).toMatch(/letters/);
	});
});

describe("ProfileForm", () => {
	it("saves a changed display name trimmed and refreshes the session", async () => {
		const typist = userEvent.setup();
		const patch = vi.spyOn(accountApi, "patchProfile").mockResolvedValue({ display_name: "Ada L" });
		const invalidate = vi.spyOn(sessionClient, "invalidate");
		await renderWithApp(<ProfileForm user={user} />);
		const save = screen.getByRole("button", { name: "Save" });
		expect(save).toBeDisabled();
		const field = screen.getByLabelText("Display name");
		await typist.clear(field);
		await typist.type(field, "  Ada L ");
		await typist.click(save);
		await waitFor(() => expect(patch).toHaveBeenCalledWith({ display_name: "Ada L" }));
		await waitFor(() => expect(invalidate).toHaveBeenCalled());
	});

	it("blocks an empty name and shows a refusal from the server", async () => {
		const typist = userEvent.setup();
		const patch = vi.spyOn(accountApi, "patchProfile").mockRejectedValue(new ApiError(400, "validation", "display_name: not allowed", "r1"));
		await renderWithApp(<ProfileForm user={user} />);
		const field = screen.getByLabelText("Display name");
		await typist.clear(field);
		expect(screen.getByText("Enter a name")).toBeInTheDocument();
		expect(screen.getByRole("button", { name: "Save" })).toBeDisabled();
		expect(patch).not.toHaveBeenCalled();
		await typist.type(field, "Bad");
		await typist.click(screen.getByRole("button", { name: "Save" }));
		expect(await screen.findByRole("alert")).toHaveTextContent("display_name: not allowed");
	});

	it("discards an edit", async () => {
		const typist = userEvent.setup();
		await renderWithApp(<ProfileForm user={user} />);
		const field = screen.getByLabelText("Display name");
		await typist.type(field, "x");
		await typist.click(screen.getByRole("button", { name: "Discard changes" }));
		expect(field).toHaveValue("Ada");
	});
});
