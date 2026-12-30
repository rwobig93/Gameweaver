import { useQuery } from "@tanstack/react-query";
import { EmptyState, type EmptyStateProps } from "@/components/ui";
import { updatesApi } from "@/features/updates/api";
import { queryKeys } from "@/lib/api/keys";
import { type UserGuidePath, userGuideUrl } from "@/lib/userGuide";
import { useCan } from "./useCan";

/**
 * An empty state that links to its user guide. Only the update status names the running version and only holders of
 * `system.update` may read it, so everyone else gets the guide on main.
 */
export function GuideEmptyState({ guide, ...props }: Omit<EmptyStateProps, "docsHref"> & { guide: UserGuidePath }) {
	const status = useQuery({
		queryKey: queryKeys.updates.status(),
		queryFn: () => updatesApi.status(),
		enabled: useCan()("system.update"),
		retry: false,
	});
	return <EmptyState {...props} docsHref={userGuideUrl(guide, status.data?.current_version)} />;
}
