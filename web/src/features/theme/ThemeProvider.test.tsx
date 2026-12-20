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

function Hydrate() {
	const { hydrate, setTheme } = useTheme();
	return (
		<div>
			<button type="button" onClick={() => hydrate({ theme: "bright", gamerMode: true, motion: "full", customColors: {} })}>
				apply
			</button>
			<button type="button" onClick={() => setTheme("darker")}>
				pick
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

	it("reports user changes but not the account look it applies", () => {
		const onPersist = vi.fn();
		render(
			<ThemeProvider onPersist={onPersist}>
				<Hydrate />
			</ThemeProvider>,
		);
		act(() => screen.getByText("apply").click());
		expect(document.documentElement.dataset.theme).toBe("bright");
		expect(document.documentElement.dataset.motion).toBe("full");
		expect(window.localStorage.getItem("gw.theme")).toBe("bright");
		expect(onPersist).not.toHaveBeenCalled();
		act(() => screen.getByText("pick").click());
		expect(onPersist).toHaveBeenCalledWith({ theme: "darker" });
	});

	it("applies custom colours from the account and ignores a bad cache", () => {
		window.localStorage.setItem("gw.custom-themes", JSON.stringify({ "custom-1": { primary: "red;}" } }));
		window.localStorage.setItem("gw.theme", "custom-1");
		render(
			<ThemeProvider>
				<Probe />
			</ThemeProvider>,
		);
		expect(document.documentElement.style.getPropertyValue("--mud-palette-primary")).toBe("");
	});
});
