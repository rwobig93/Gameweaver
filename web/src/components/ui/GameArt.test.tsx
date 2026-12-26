import { fireEvent, render, screen } from "@testing-library/react";
import { GameArt } from "./GameArt";

describe("GameArt", () => {
	it("shows the default picture of its kind for an empty address", () => {
		const { container, rerender } = render(<GameArt kind="cover" src={null} />);
		expect(container.querySelector("img")).toHaveAttribute("src", "/images/game-default-vertical.jpg");
		expect(container.querySelector("img")).toHaveAttribute("alt", "");
		rerender(<GameArt kind="header" src="" name="Cover of Alpha" />);
		expect(screen.getByRole("img", { name: "Cover of Alpha" })).toHaveAttribute("src", "/images/game-default-horizontal.jpg");
	});

	it("falls back once when the picture cannot be loaded, and tries a new address again", () => {
		const onFallback = vi.fn();
		const { container, rerender } = render(<GameArt kind="header" src="/api/v1/games/g1/images/header?v=1" onFallback={onFallback} />);
		const image = container.querySelector("img") as HTMLImageElement;
		fireEvent.error(image);
		expect(image).toHaveAttribute("src", "/images/game-default-horizontal.jpg");
		fireEvent.error(image);
		expect(onFallback).toHaveBeenCalledTimes(1);
		rerender(<GameArt kind="header" src="/api/v1/games/g1/images/header?v=2" />);
		expect(image).toHaveAttribute("src", "/api/v1/games/g1/images/header?v=2");
	});
});
