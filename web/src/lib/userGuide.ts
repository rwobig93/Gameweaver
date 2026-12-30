/** A page of the user guide, as its path in the repository; written out so the docs link check finds it. */
export type UserGuidePath = `docs/user/${string}.md`;

const BASE = "https://github.com/rwobig93/Gameweaver/blob";
const RELEASE_VERSION = /^\d+\.\d+\.\d+$/;
/** The version of a build that is no release. */
const DEVELOPMENT_VERSION = "0.0.0";

/** The published guide as released in `version`; anything but a release version links to main. */
export function userGuideUrl(guide: UserGuidePath, version?: string): string {
	const release = version !== undefined && version !== DEVELOPMENT_VERSION && RELEASE_VERSION.test(version);
	return `${BASE}/${release ? `v${version}` : "main"}/${guide}`;
}
