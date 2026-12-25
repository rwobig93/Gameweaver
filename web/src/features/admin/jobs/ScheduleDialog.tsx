import { useMutation } from "@tanstack/react-query";
import { type FormEvent, useState } from "react";
import { Button, Dialog, TextField } from "@/components/ui";
import { ActionError } from "../ActionError";
import classes from "../Admin.module.css";
import { jobName } from "../labels";
import { type JobView, jobsApi } from "./api";

/** Overrides a job's schedule or restores its default; the server explains a schedule it refuses. */
export function ScheduleDialog({ job, onSaved }: { job: JobView; onSaved: () => void }) {
	const [open, setOpen] = useState(false);
	const [text, setText] = useState(job.schedule);
	const save = useMutation({
		mutationFn: (schedule: string | null) => jobsApi.setSchedule(job.name, schedule),
		onSuccess: () => {
			setOpen(false);
			onSaved();
		},
	});
	const submit = (event: FormEvent): void => {
		event.preventDefault();
		save.mutate(text.trim());
	};
	return (
		<Dialog
			open={open}
			onOpenChange={(next) => {
				setOpen(next);
				if (next) {
					setText(job.schedule);
					save.reset();
				}
			}}
			trigger={<Button intent="neutral">Schedule</Button>}
			title={`Schedule of ${jobName(job.name)}`}
			description="A time of day such as 03:30, a cron expression, or an interval the server accepts."
		>
			<form onSubmit={submit} className={classes.form}>
				<TextField label="Schedule" value={text} onChange={(event) => setText(event.target.value)} hint={`Default: ${job.default_schedule}`} />
				<ActionError error={save.error} />
				<div className={classes.between}>
					<Button type="submit" variant="filled" pending={save.isPending} disabled={text.trim() === ""}>
						Save
					</Button>
					{job.overridden ? (
						<Button intent="neutral" disabled={save.isPending} onClick={() => save.mutate(null)}>
							Restore default
						</Button>
					) : null}
				</div>
			</form>
		</Dialog>
	);
}
