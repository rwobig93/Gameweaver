import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useId, useState } from "react";
import { Button } from "@/components/ui";
import { describeError } from "@/lib/api/describeError";
import { queryKeys } from "@/lib/api/keys";
import classes from "./Account.module.css";
import { accountApi, avatarUrl } from "./api";

const ACCEPT = "image/png,image/jpeg,image/webp";

/** Choose a picture, send it and show what the server stored. The server accepts PNG, JPEG or WebP up to its size limit and stores a 256 pixel PNG. */
export function AvatarUpload({ userId, name }: { userId: string; name: string }) {
	const queryClient = useQueryClient();
	const inputId = useId();
	const [message, setMessage] = useState<string | null>(null);
	const preferences = useQuery({ queryKey: queryKeys.account.preferences(), queryFn: () => accountApi.preferences(), retry: false });
	const etag = preferences.data?.avatar_etag ?? null;

	const upload = useMutation({
		mutationFn: (file: File) => accountApi.uploadAvatar(file),
		onSuccess: (saved) => {
			setMessage(null);
			queryClient.setQueryData(queryKeys.account.preferences(), saved);
		},
		onError: (error) => setMessage(describeError(error).message),
	});
	const remove = useMutation({
		mutationFn: () => accountApi.removeAvatar(),
		onSuccess: async () => {
			setMessage(null);
			await queryClient.invalidateQueries({ queryKey: queryKeys.account.preferences() });
		},
		onError: (error) => setMessage(describeError(error).message),
	});

	return (
		<section className={classes.section} aria-label="Avatar">
			<h2>Avatar</h2>
			<div className={classes.row}>
				{etag ? (
					<img className={classes.avatarImage} src={avatarUrl(userId, etag)} alt={`Avatar of ${name}`} width={96} height={96} />
				) : (
					<p className={classes.muted}>No picture yet; your initials are shown instead.</p>
				)}
			</div>
			<div className={classes.row}>
				<label htmlFor={inputId}>Choose a picture (PNG, JPEG or WebP)</label>
				<input
					id={inputId}
					type="file"
					accept={ACCEPT}
					disabled={upload.isPending}
					onChange={(event) => {
						const file = event.target.files?.[0];
						event.target.value = "";
						if (file) {
							upload.mutate(file);
						}
					}}
				/>
				{etag ? (
					<Button intent="error" pending={remove.isPending} onClick={() => remove.mutate()}>
						Remove picture
					</Button>
				) : null}
			</div>
			{message ? (
				<p role="alert" className={classes.error}>
					{message}
				</p>
			) : null}
		</section>
	);
}
