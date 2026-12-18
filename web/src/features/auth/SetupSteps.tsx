import { type ComponentType, useState } from "react";
import classes from "./AuthPage.module.css";
import { SetupAccountStep } from "./SetupAccountStep";
import { SetupSmtpStep } from "./SetupSmtpStep";

export interface SetupStepProps {
	/** Call when the step is finished; the last step lands on the dashboard. */
	onDone: () => void;
}

export interface SetupStepDefinition {
	id: string;
	label: string;
	Component: ComponentType<SetupStepProps>;
}

/** Steps in order; append one for each extra setup stage. */
export const SETUP_STEPS: readonly SetupStepDefinition[] = [
	{ id: "account", label: "Admin account", Component: SetupAccountStep },
	{ id: "smtp", label: "Email", Component: SetupSmtpStep },
];

export interface SetupStepsProps {
	steps?: readonly SetupStepDefinition[];
	onFinished: () => void;
}

export function SetupSteps({ steps = SETUP_STEPS, onFinished }: SetupStepsProps) {
	const [index, setIndex] = useState(0);
	const current = steps[index];
	if (!current) {
		return null;
	}
	const { Component } = current;
	const next = (): void => {
		if (index + 1 >= steps.length) {
			onFinished();
		} else {
			setIndex(index + 1);
		}
	};

	return (
		<>
			{steps.length > 1 ? (
				<ol className={classes.steps} aria-label="Setup steps">
					{steps.map((step, position) => (
						<li key={step.id} aria-current={position === index ? "step" : undefined}>
							{position + 1}. {step.label}
						</li>
					))}
				</ol>
			) : null}
			<Component key={current.id} onDone={next} />
		</>
	);
}
