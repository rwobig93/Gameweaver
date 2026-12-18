import { render, screen } from "@testing-library/react";
import { axeViolations } from "@/test/axe";
import { ProviderButtons, providerStartPath } from "./ProviderButtons";
import { safeProviderUrl } from "./providerRedirect";

describe("ProviderButtons", () => {
	it("links each provider to its start route with the encoded return path and has no accessibility violations", async () => {
		const { container } = render(
			<ProviderButtons
				returnTo="/servers?tab=files"
				providers={[
					{ slug: "google", display_name: "Google", kind: "google" },
					{ slug: "corp-sso", display_name: "Corp SSO", kind: "oidc" },
				]}
			/>,
		);
		expect(screen.getByRole("link", { name: "Sign in with Google" })).toHaveAttribute(
			"href",
			"/api/v1/auth/oidc/google/start?return_to=%2Fservers%3Ftab%3Dfiles",
		);
		expect(screen.getByRole("link", { name: "Sign in with Corp SSO" })).toBeInTheDocument();
		expect(container.querySelectorAll("svg")).toHaveLength(2);
		expect(container.querySelector("[style]")).toBeNull();
		expect(await axeViolations(container)).toEqual([]);
	});

	it("renders nothing without providers", () => {
		const { container } = render(<ProviderButtons providers={[]} returnTo="/" />);
		expect(container).toBeEmptyDOMElement();
	});

	it("encodes a provider name that is not a plain slug", () => {
		expect(providerStartPath("a/b", "/")).toBe("/api/v1/auth/oidc/a%2Fb/start?return_to=%2F");
	});
});

describe("safeProviderUrl", () => {
	it("only lets https addresses through", () => {
		expect(safeProviderUrl("https://idp.example.test/authorize?x=1")).toBe("https://idp.example.test/authorize?x=1");
		for (const bad of ["http://idp.example.test/", "javascript:alert(1)", "data:text/html,x", "//idp.example.test/", "not a url", ""]) {
			expect(safeProviderUrl(bad), bad).toBeNull();
		}
	});
});
