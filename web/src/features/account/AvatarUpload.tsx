import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useState } from "react";
import { Section, Stack } from "@/components/layout";
import { Alert, Button, FileInput, Text } from "@/components/ui";
import { describeError } from "@/lib/api/describeError";
import { queryKeys } from "@/lib/api/keys";
import classes from "./Account.module.css";
import { accountApi, avatarUrl } from "./api";

const ACCEPT = "image/png,image/jpeg,image/webp";

/** Choose a picture, send it and show what the server stored. The server accepts PNG, JPEG or WebP up to its size limit and stores a 256 pixel PNG. */
export function AvatarUpload({ userId, name }: { userId: string; name: string }) {
	const queryClient = useQueryClient();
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
		<Section title="Avatar">
			<Stack direction="row">
				{etag ? (
					<img className={classes.avatarImage} src={avatarUrl(userId, etag)} alt={`Avatar of ${name}`} width={96} height={96} />
				) : (
					<Text tone="muted">No picture yet; your initials are shown instead.</Text>
				)}
			</Stack>
			<div className={classes.fields}>
				<FileInput
					label="Choose a picture (PNG, JPEG or WebP)"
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
			</div>
			{etag ? (
				<div>
					<Button intent="error" pending={remove.isPending} onClick={() => remove.mutate()}>
						Remove picture
					</Button>
				</div>
			) : null}
			{message ? <Alert tone="error">{message}</Alert> : null}
		</Section>
	);
}
