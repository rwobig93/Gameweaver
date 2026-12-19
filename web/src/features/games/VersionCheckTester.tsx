import { useMutation } from "@tanstack/react-query";
import { Button, ErrorState } from "@/components/ui";
import { describeError } from "@/lib/api/describeError";
import { gamesApi, type VersionCheckSetup } from "./api";
import classes from "./Games.module.css";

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
		<div className={classes.section}>
			<div>
				<Button pending={test.isPending} disabled={!setup} onClick={() => setup && test.mutate(setup)}>
					Test the check
				</Button>
			</div>
			<div aria-live="polite">
				{error ? <ErrorState message={error.message} {...(error.requestId ? { requestId: error.requestId } : {})} /> : null}
				{report ? (
					<section aria-label="Check result">
						<dl className={classes.report}>
							<dt>Version</dt>
							<dd>{report.version ?? "not found"}</dd>
							<dt>Download URL</dt>
							<dd>{report.download_url ?? "not selected"}</dd>
							<dt>Published hash</dt>
							<dd>{report.hash ?? "not selected"}</dd>
							{report.follow_url ? (
								<>
									<dt>Second request</dt>
									<dd>{report.follow_url}</dd>
								</>
							) : null}
						</dl>
						{report.errors.length > 0 ? (
							<ul role="alert">
								{report.errors.map((message) => (
									<li key={message}>{message}</li>
								))}
							</ul>
						) : null}
					</section>
				) : null}
			</div>
		</div>
	);
}
