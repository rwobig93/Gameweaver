import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { render, screen, waitFor } from "@testing-library/react";
import { axeViolations } from "@/test/axe";
import { AddressHint } from "./AddressHint";
import { authApi } from "./api";

function renderHint(originAllowed: boolean, secureCookie: boolean, secureContext: boolean) {
	vi.stubGlobal("isSecureContext", secureContext);
	const status = vi.spyOn(authApi, "setupStatus").mockResolvedValue({ required: false, origin_allowed: originAllowed, secure_cookie: secureCookie });
	const client = new QueryClient();
	const view = render(
		<QueryClientProvider client={client}>
			<AddressHint />
		</QueryClientProvider>,
	);
	return { ...view, status, client };
}

describe("AddressHint", () => {
	afterEach(() => {
		vi.restoreAllMocks();
		vi.unstubAllGlobals();
	});

	it.each([
		["the server refuses changes from this address", false, false, false],
		["the server refuses this HTTPS address", false, true, true],
		["the cookie is for HTTPS only and the page is plain HTTP", true, true, false],
	])("names public_url and the typed address when %s", async (_, originAllowed, secureCookie, secureContext) => {
		const { container } = renderHint(originAllowed, secureCookie, secureContext);
		const hint = await screen.findByRole("status");
		expect(hint).toHaveTextContent(`set http.public_url to ${window.location.origin} and restart the server`);
		expect(await axeViolations(container)).toEqual([]);
	});

	it.each([
		["plain HTTP with a matching public_url", false, false],
		["HTTPS", true, true],
		["localhost, where Secure cookies work", true, true],
	])("stays silent for %s", async (_, secureCookie, secureContext) => {
		const { client, status } = renderHint(true, secureCookie, secureContext);
		await waitFor(() => expect(status).toHaveBeenCalled());
		await waitFor(() => expect(client.isFetching()).toBe(0));
		expect(screen.queryByRole("status")).toBeNull();
	});
});
