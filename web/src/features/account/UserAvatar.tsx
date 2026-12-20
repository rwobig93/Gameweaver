import { useQuery } from "@tanstack/react-query";
import { queryKeys } from "@/lib/api/keys";
import classes from "./Account.module.css";
import { accountApi, avatarUrl } from "./api";

export interface UserAvatarProps {
	userId: string;
	/** Used for the initials shown while there is no picture. */
	name: string;
	className?: string;
}

function initialsOf(name: string): string {
	return name.trim().slice(0, 2).toUpperCase() || "?";
}

/** The signed-in user's picture, or their initials. Other accounts' pictures are not loaded here. */
export function UserAvatar({ userId, name, className }: UserAvatarProps) {
	const preferences = useQuery({ queryKey: queryKeys.account.preferences(), queryFn: () => accountApi.preferences(), retry: false });
	const etag = preferences.data?.avatar_etag ?? null;
	if (etag) {
		return <img className={className ?? classes.avatarSmall} src={avatarUrl(userId, etag)} alt="" width={32} height={32} />;
	}
	return <span aria-hidden="true">{initialsOf(name)}</span>;
}
