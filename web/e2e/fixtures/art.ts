export type ArtKind = "cover" | "header";

const SIZES = { cover: [300, 450], header: [460, 215] } as const;

/** A drawn landscape as SVG in the shape of a cover or a header, so no publisher artwork is part of the tests. */
export function gameArtwork(kind: ArtKind): string {
	const [w, h] = SIZES[kind];
	return `<svg xmlns="http://www.w3.org/2000/svg" width="${w}" height="${h}" viewBox="0 0 ${w} ${h}"><rect width="${w}" height="${h}" fill="#14507a"/><circle cx="${w * 0.7}" cy="${h * 0.3}" r="${h * 0.18}" fill="#ffd166"/><path d="M0 ${h} L${w * 0.35} ${h * 0.45} L${w * 0.6} ${h * 0.8} L${w * 0.75} ${h * 0.6} L${w} ${h} Z" fill="#1f7a4d"/></svg>`;
}
