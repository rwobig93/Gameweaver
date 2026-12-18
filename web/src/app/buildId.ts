/** Identifies the running bundle; a reload guard is keyed by it so a new build starts with a clean slate. */
export const BUILD_ID: string = import.meta.env.VITE_GW_BUILD_ID ?? "dev";
