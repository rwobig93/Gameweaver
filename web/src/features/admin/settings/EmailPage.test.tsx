import { screen } from "@testing-library/react";
import { renderWithApp } from "@/test/renderApp";
import { adminSettingsApi } from "./api";
import { EmailPage } from "./EmailPage";

describe("EmailPage", () => {
	beforeEach(() => window.sessionStorage.clear());
	afterEach(() => vi.restoreAllMocks());

	it("warns about unverified certificates without the section being opened", async () => {
		vi.spyOn(adminSettingsApi, "smtpStatus").mockResolvedValue({
			status: "verified",
			certificate_verification_off: true,
			outbox: { queued: 0, sent: 0, failed: 0 },
		} as never);
		vi.spyOn(adminSettingsApi, "failedOutbox").mockResolvedValue([]);
		await renderWithApp(<EmailPage defaultRecipient="" />);
		expect(await screen.findByText(/trust all certificates/)).toBeVisible();
		expect(screen.getByRole("button", { name: "SMTP settings" })).toHaveAttribute("aria-expanded", "false");
	});
});
