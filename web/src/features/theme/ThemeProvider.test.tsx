import { act, render, screen } from "@testing-library/react";
import { ThemeProvider } from "./ThemeProvider";
import { useTheme } from "./themeContext";

function Probe() {
	const { themeId, setTheme, setGamerMode, motion } = useTheme();
	return (
		<div>
			<span data-testid="theme">{themeId}</span>
			<button type="button" onClick={() => setTheme("hackerman")}>
				hack
			</button>
			<button type="button" onClick={() => setGamerMode(true)}>
				gamer
			</button>
			<button type="button" onClick={() => motion.setPreference("reduced")}>
				reduce
			</button>
		</div>
	);
}

describe("ThemeProvider", () => {
	afterEach(() => {
		window.localStorage.clear();
		for (const name of ["data-theme", "data-gamer", "data-motion", "data-hidden"]) {
			document.documentElement.removeAttribute(name);
		}
	});

	it("defaults to the dark theme and sets root attributes", () => {
		render(
			<ThemeProvider>
				<Probe />
			</ThemeProvider>,
		);
		expect(screen.getByTestId("theme")).toHaveTextContent("dark");
		expect(document.documentElement.dataset.theme).toBe("dark");
		expect(document.documentElement.dataset.motion).toBe("system");
		expect(document.documentElement).not.toHaveAttribute("data-gamer");
	});

	it("applies and persists the chosen theme, gamer mode and motion", () => {
		render(
			<ThemeProvider>
				<Probe />
			</ThemeProvider>,
		);
		act(() => screen.getByText("hack").click());
		act(() => screen.getByText("gamer").click());
		act(() => screen.getByText("reduce").click());
		expect(document.documentElement.dataset.theme).toBe("hackerman");
		expect(document.documentElement).toHaveAttribute("data-gamer");
		expect(document.documentElement.dataset.motion).toBe("reduced");
		expect(window.localStorage.getItem("gw.theme")).toBe("hackerman");
		expect(window.localStorage.getItem("gw.motion")).toBe("reduced");
	});
});
