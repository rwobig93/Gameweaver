import { createFileRoute, type SearchSchemaInput, useNavigate } from "@tanstack/react-router";
import { useState } from "react";
import { z } from "zod";
import { PROFILE_TABS, ProfileDetail, UnsavedGuard } from "@/features/profiles";

const searchSchema = z.object({ tab: z.enum(PROFILE_TABS).catch("config") });

export const Route = createFileRoute("/_authed/profiles/$profileId")({
	validateSearch: (search: Record<string, unknown> & SearchSchemaInput) => searchSchema.parse(search),
	staticData: { crumb: "Profile" },
	component: ProfileRoute,
});

function ProfileRoute() {
	const { profileId } = Route.useParams();
	const { tab } = Route.useSearch();
	const navigate = useNavigate();
	const [dirty, setDirty] = useState(false);
	return (
		<>
			<UnsavedGuard dirty={dirty} />
			<ProfileDetail
				profileId={profileId}
				tab={tab}
				onTabChange={(next) => void navigate({ to: ".", search: { tab: next }, replace: true })}
				onDirtyChange={setDirty}
				onDeleted={() => void navigate({ to: "/profiles" })}
				onCloned={(id) => void navigate({ to: "/profiles/$profileId", params: { profileId: id } })}
			/>
		</>
	);
}
