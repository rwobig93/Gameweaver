import { act, render, screen } from "@testing-library/react";
import { buildWatcher } from "@/lib/api/client";
import { NewVersionBanner } from "./NewVersionBanner";

describe("NewVersionBanner", () => {
	afterEach(() => act(() => buildWatcher.store.set(false)));

	it("appears once the server reports another build", () => {
		render(<NewVersionBanner />);
		expect(screen.queryByRole("status")).toBeNull();
		act(() => buildWatcher.store.set(true));
		expect(screen.getByRole("status")).toHaveTextContent("A new version is available - reload");
		expect(screen.getByRole("button", { name: "Reload" })).toBeInTheDocument();
	});
});
