import { act, render, screen } from "@testing-library/react";
import { Toaster } from "@/components/ui";
import { ApiError } from "@/lib/api/errors";
import { mutationErrors } from "@/lib/api/queryClient";
import { ApiBindings } from "./ApiBindings";

vi.mock("@tanstack/react-router", () => ({
	useRouter: () => ({ navigate: vi.fn(), history: { push: vi.fn() }, state: { location: { href: "/", pathname: "/" } } }),
}));

describe("ApiBindings", () => {
	it("toasts a failed mutation with the request id and a copy button", async () => {
		render(
			<Toaster>
				<ApiBindings />
			</Toaster>,
		);
		act(() => mutationErrors.report(new ApiError(409, "conflict", "Name already taken", "req-42")));
		expect(await screen.findByText("Name already taken")).toBeInTheDocument();
		expect(screen.getByText("Request id: req-42")).toBeInTheDocument();
		expect(screen.getByRole("button", { name: "Copy request id" })).toBeInTheDocument();
	});

	it("stays quiet for 401 answers, which redirect instead", () => {
		render(
			<Toaster>
				<ApiBindings />
			</Toaster>,
		);
		act(() => mutationErrors.report(new ApiError(401, "unauthorized", "Sign in again", "req-1")));
		expect(screen.queryByText("Sign in again")).toBeNull();
	});
});
