import { useMutation } from "@tanstack/react-query";
import { KeyValueList } from "@/components/data";
import { Stack } from "@/components/layout";
import { Alert, Button, ErrorState } from "@/components/ui";
import { describeError } from "@/lib/api/describeError";
import { gamesApi, type VersionCheckSetup } from "./api";

export interface VersionCheckTesterProps {
	gameId: string;
	/** The setup as the form holds it, or null while it is not valid enough to test. */
	setup: VersionCheckSetup | null;
}

/** Runs the check as configured without saving it and shows what each selector extracted. */
export function VersionCheckTester({ gameId, setup }: VersionCheckTesterProps) {
	const test = useMutation({ mutationFn: (body: VersionCheckSetup) => gamesApi.testVersionCheck(gameId, body) });
	const report = test.data;
	const error = test.isError ? describeError(test.error) : null;

	return (
		<Stack>
			<div>
				<Button intent="neutral" pending={test.isPending} disabled={!setup} onClick={() => setup && test.mutate(setup)}>
					Test the check
				</Button>
			</div>
			<div aria-live="polite">
				{error ? <ErrorState message={error.message} {...(error.requestId ? { requestId: error.requestId } : {})} /> : null}
				{report ? (
					<section aria-label="Check result">
						<Stack>
							<KeyValueList
								items={[
									{ label: "Version", value: report.version ?? "not found" },
									{ label: "Download URL", value: report.download_url ?? "not selected" },
									...(report.file_name ? [{ label: "File name", value: report.file_name }] : []),
									{ label: "Published hash", value: report.hash ?? "not selected" },
									...(report.follow_url ? [{ label: "Second request", value: report.follow_url }] : []),
								]}
							/>
							{report.errors.length > 0 ? (
								<Alert tone="error">
									<ul>
										{report.errors.map((message) => (
											<li key={message}>{message}</li>
										))}
									</ul>
								</Alert>
							) : null}
						</Stack>
					</section>
				) : null}
			</div>
		</Stack>
	);
}
