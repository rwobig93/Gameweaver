import { type ComponentPropsWithRef, useState } from "react";
import { cx } from "./cx";
import classes from "./GameArt.module.css";

export type GameArtKind = "cover" | "header";

const ART = {
	cover: { fallback: "/images/game-default-vertical.jpg", width: 600, height: 900 },
	header: { fallback: "/images/game-default-horizontal.jpg", width: 460, height: 215 },
} as const;

export interface GameArtProps extends Omit<ComponentPropsWithRef<"img">, "src" | "alt" | "onError" | "loading"> {
	/** `cover` is the tall 2:3 picture, `header` the wide 460:215 one. */
	kind: GameArtKind;
	/** Address on this server, or a data address for a preview; empty shows the default picture. */
	src: string | null | undefined;
	/** The game name, where no text beside the picture already says it; left out the picture is decorative. */
	name?: string | undefined;
	lazy?: boolean;
	/** The picture at `src` could not be loaded and the default one is shown. */
	onFallback?: () => void;
}

/** The art of a game in a box of fixed shape, with the default picture when there is none or it fails to load. */
export function GameArt({ kind, src, name = "", lazy = false, onFallback, className, ...rest }: GameArtProps) {
	const [failed, setFailed] = useState<string | null>(null);
	const own = src && src !== failed ? src : null;
	const art = ART[kind];
	return (
		<img
			{...rest}
			className={cx(classes.art, classes[kind], className)}
			src={own ?? art.fallback}
			alt={name}
			width={art.width}
			height={art.height}
			loading={lazy ? "lazy" : undefined}
			onError={
				own
					? () => {
							setFailed(own);
							onFallback?.();
						}
					: undefined
			}
		/>
	);
}
