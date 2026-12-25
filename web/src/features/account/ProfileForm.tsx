import { useMutation } from "@tanstack/react-query";
import { useRouter } from "@tanstack/react-router";
import { type FormEvent, useState } from "react";
import { KeyValueList } from "@/components/data";
import { Section } from "@/components/layout";
import { Alert, Badge, Button, TextField } from "@/components/ui";
import { type Session, sessionClient } from "@/features/shell/session";
import { describeError } from "@/lib/api/describeError";
import classes from "./Account.module.css";
import { AvatarUpload } from "./AvatarUpload";
import { accountApi } from "./api";
import { DISPLAY_NAME_MAX, displayNameProblem } from "./displayName";

/** The account's identity as the server knows it, with display name editing and the avatar upload. */
export function ProfileForm({ user }: { user: Session["user"] }) {
	const router = useRouter();
	const current = user.display_name || user.username;
	const [draft, setDraft] = useState<string | null>(null);
	const value = draft ?? current;
	const problem = draft === null ? null : displayNameProblem(draft);
	const dirty = draft !== null && draft.trim() !== current;

	const save = useMutation({
		mutationFn: (name: string) => accountApi.patchProfile({ display_name: name }),
		onSuccess: async () => {
			setDraft(null);
			sessionClient.invalidate();
			await router.invalidate();
		},
	});
	const submit = (event: FormEvent): void => {
		event.preventDefault();
		if (dirty && problem === null) {
			save.mutate(value.trim());
		}
	};

	return (
		<>
			<form onSubmit={submit} aria-label="Profile">
				<Section
					title="Details"
					footer={
						<>
							<Button intent="neutral" disabled={draft === null} onClick={() => setDraft(null)}>
								Discard changes
							</Button>
							<Button type="submit" variant="filled" disabled={!dirty || problem !== null} pending={save.isPending}>
								Save
							</Button>
						</>
					}
				>
					<div className={classes.fields}>
						<TextField
							label="Display name"
							value={value}
							maxLength={DISPLAY_NAME_MAX}
							autoComplete="nickname"
							error={problem ?? undefined}
							hint="Shown to other people next to your servers and in sharing lists."
							onChange={(event) => setDraft(event.target.value)}
						/>
					</div>
					{save.isError ? <Alert tone="error">{describeError(save.error).message}</Alert> : null}
					<KeyValueList
						items={[
							{ label: "Username", value: user.username },
							{
								label: "Email",
								value: (
									<>
										{user.email ?? "None"} {user.email && !user.email_verified ? <Badge tone="warning">Not confirmed</Badge> : null}
									</>
								),
							},
						]}
					/>
				</Section>
			</form>
			<AvatarUpload userId={user.id} name={current} />
		</>
	);
}
