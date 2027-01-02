import { keepPreviousData, useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useRouter } from "@tanstack/react-router";
import { type RefObject, useEffect, useMemo, useRef, useState } from "react";
import { ActionBar, Section, Stack } from "@/components/layout";
import { Alert, Button, EmptyState, ErrorState, Skeleton, useToast } from "@/components/ui";
import { ApiError } from "@/lib/api/errors";
import { queryKeys } from "@/lib/api/keys";
import { randomUuid } from "@/lib/uuid";
import { type CreateBody, type PortRole, wizardApi } from "./api";
import {
	EMPTY_VALUES,
	type FieldErrors,
	PORT_ROLES,
	STEP_LABELS,
	STEPS,
	type StepContext,
	type StepId,
	settingKey,
	validateStep,
	type WizardValues,
} from "./schema";
import { AccessStep, GameStep, HostStep, ReviewStep, SettingsStep } from "./steps";
import { useDraft } from "./useDraft";
import classes from "./Wizard.module.css";

export interface CreateWizardProps {
	/** Account id; the draft is kept per account. */
	userId: string;
}

interface Attempt {
	signature: string;
	key: string;
}

function messageOf(error: unknown): { text: string; requestId: string } {
	if (error instanceof ApiError) {
		return { text: error.message, requestId: error.requestId };
	}
	return { text: "The server could not be created. Try again.", requestId: "" };
}

/** Step-by-step create-server form; a repeated submit sends the same idempotency key. */
export function CreateWizard({ userId }: CreateWizardProps) {
	const router = useRouter();
	const { toast } = useToast();
	const draft = useDraft(userId);
	const [restored] = useState(() => draft.load());
	const [values, setValues] = useState<WizardValues>(() => (restored ? { ...EMPTY_VALUES, ...restored.values } : EMPTY_VALUES));
	const [step, setStep] = useState<StepId>(restored?.step ?? "game");
	const [reached, setReached] = useState(() => Math.max(STEPS.indexOf(restored?.step ?? "game"), 0));
	const [touched, setTouched] = useState<ReadonlySet<string>>(new Set());
	const [attempted, setAttempted] = useState(false);
	const [submitError, setSubmitError] = useState<{ text: string; requestId: string } | null>(null);
	const [focusToken, setFocusToken] = useState(0);
	const [headingToken, setHeadingToken] = useState(0);
	const headingRef = useRef<HTMLHeadingElement>(null);
	const bodyRef = useRef<HTMLDivElement>(null);
	const summaryRef = useRef<HTMLDivElement>(null);
	const attempt = useRef<Attempt | null>(null);
	const submitting = useRef(false);

	useEffect(() => {
		draft.save(step, values);
	}, [draft, step, values]);

	const games = useQuery({ queryKey: queryKeys.wizard.games(), queryFn: () => wizardApi.games() });
	const profiles = useQuery({
		queryKey: queryKeys.wizard.profiles(values.gameId),
		queryFn: () => wizardApi.sharedProfiles(values.gameId),
		enabled: Boolean(values.gameId),
	});
	const client = useQueryClient();
	const options = useQuery({
		queryKey: queryKeys.wizard.options(values.gameId, values.hostId || null, values.sharedProfileId || null),
		queryFn: () => wizardApi.options(values.gameId, values.hostId || null, values.sharedProfileId || null),
		enabled: Boolean(values.gameId),
		placeholderData: keepPreviousData,
	});

	// Required settings start as real values, once per answer so that a field the user clears stays empty
	const settings = options.isPlaceholderData ? undefined : options.data?.settings;
	const [filled, setFilled] = useState<typeof settings>(undefined);
	if (settings !== filled) {
		setFilled(settings);
		const required = settings?.filter((setting) => setting.required) ?? [];
		setValues((current) => ({
			...current,
			...Object.fromEntries(
				required.filter((setting) => !current[settingKey(setting.name)]).map((setting) => [settingKey(setting.name), String(setting.default)]),
			),
		}));
	}

	const context = useMemo<StepContext>(
		() => ({
			settings: options.data?.settings ?? [],
			passwords: options.data?.passwords ?? [],
			name: options.data?.name ?? null,
			variables: options.data?.variables ?? [],
			portRoles: options.data?.ports?.ports.map((port) => port.role) ?? [],
			eulaRequired: options.data?.acceptances.some((a) => a.kind === "eula" && a.required) ?? false,
			eligibleHosts: new Set(options.data?.hosts.filter((host) => host.eligible && host.affordable).map((host) => host.id)),
		}),
		[options.data],
	);

	const allErrors = useMemo(() => validateStep(step, values, context), [step, values, context]);
	const errors = useMemo<FieldErrors>(() => {
		if (attempted) {
			return allErrors;
		}
		return Object.fromEntries(Object.entries(allErrors).filter(([field]) => touched.has(field)));
	}, [allErrors, attempted, touched]);
	const errorFields = Object.keys(errors);

	useEffect(() => {
		if (headingToken > 0) {
			headingRef.current?.focus();
		}
	}, [headingToken]);

	useEffect(() => {
		if (submitError) {
			summaryRef.current?.focus();
		}
	}, [submitError]);

	useEffect(() => {
		if (focusToken > 0) {
			bodyRef.current?.querySelector<HTMLElement>('[aria-invalid="true"]')?.focus();
		}
	}, [focusToken]);

	const goTo = (next: StepId) => {
		setStep(next);
		setHeadingToken((n) => n + 1);
		setTouched(new Set());
		setAttempted(false);
		setReached((current) => Math.max(current, STEPS.indexOf(next)));
	};

	const change = (patch: Partial<WizardValues>) => setValues((current) => ({ ...current, ...patch }));
	const blur = (field: string) => setTouched((current) => new Set(current).add(field));

	const create = useMutation({
		mutationFn: async (start: boolean) => {
			const body = buildBody(values, context.variables);
			const signature = JSON.stringify(body);
			if (attempt.current?.signature !== signature) {
				attempt.current = { signature, key: randomUuid() };
			}
			const created = await wizardApi.create(body, attempt.current.key);
			const notes: string[] = [];
			if (values.portMode === "manual") {
				try {
					await wizardApi.setPorts(created.server.id, created.server.version, portsOf(values, context.portRoles));
				} catch (error) {
					notes.push(`The ports could not be set: ${messageOf(error).text}`);
				}
			}
			if (start) {
				try {
					await wizardApi.start(created.server.id);
				} catch (error) {
					notes.push(`The server was created but not started: ${messageOf(error).text}`);
				}
			}
			return { created, notes };
		},
		onSuccess: ({ created, notes }) => {
			draft.clear();
			void client.invalidateQueries({ queryKey: queryKeys.currency.all() });
			for (const note of notes) {
				toast({ title: "Server created", description: note, tone: "warning" });
			}
			router.history.push(`/servers/${created.server.id}?tab=activity`);
		},
		onError: (error) => {
			setSubmitError(messageOf(error));
		},
		onSettled: () => {
			submitting.current = false;
		},
	});

	const submit = (start: boolean) => {
		if (submitting.current) {
			return;
		}
		const invalid = STEPS.find((id) => Object.keys(validateStep(id, values, context)).length > 0);
		if (invalid) {
			if (invalid !== step) {
				goTo(invalid);
			}
			setAttempted(true);
			setFocusToken((n) => n + 1);
			return;
		}
		submitting.current = true;
		setSubmitError(null);
		create.mutate(start);
	};

	const next = () => {
		if (Object.keys(allErrors).length > 0) {
			setAttempted(true);
			setFocusToken((n) => n + 1);
			return;
		}
		const index = STEPS.indexOf(step);
		const target = STEPS[index + 1];
		if (target) {
			goTo(target);
		}
	};

	const back = () => {
		const target = STEPS[STEPS.indexOf(step) - 1];
		if (target) {
			goTo(target);
		}
	};

	const loadError = games.error ?? profiles.error ?? options.error;
	const game = games.data?.find((candidate) => candidate.id === values.gameId);
	const profileName = profiles.data?.find((profile) => profile.id === values.sharedProfileId)?.name ?? "Game default";
	const hostName = options.data?.hosts.find((host) => host.id === values.hostId)?.name ?? "";
	const index = STEPS.indexOf(step);

	const stepProps = { values, errors, change, blur };
	let body: React.ReactNode;
	if (step === "game") {
		body = games.isPending ? <Skeleton /> : <GameStep {...stepProps} games={games.data ?? []} />;
	} else if (options.isPending && values.gameId) {
		body = <Skeleton />;
	} else if (step === "host") {
		body = <HostStep {...stepProps} options={options.data} game={game} />;
	} else if (step === "settings") {
		body = <SettingsStep {...stepProps} options={options.data} profiles={profiles.data ?? []} />;
	} else if (step === "access") {
		body = <AccessStep {...stepProps} options={options.data} optionsLoading={options.isFetching} />;
	} else {
		body = <ReviewStep {...stepProps} options={options.data} game={game} profileName={profileName} hostName={hostName} edit={goTo} />;
	}

	if (games.isSuccess && games.data.length === 0) {
		return <EmptyState title="No games yet" description="Add a game to the catalog before creating a server." />;
	}

	return (
		<form
			className={classes.wizard}
			noValidate
			onSubmit={(event) => {
				event.preventDefault();
				if (step === "review") {
					submit(false);
				} else {
					next();
				}
			}}
		>
			<nav aria-label="Create server steps">
				<ol className={classes.stepper}>
					{STEPS.map((id, i) => (
						<li key={id}>
							<button
								type="button"
								className={classes.stepButton}
								aria-current={id === step ? "step" : undefined}
								disabled={i > reached || id === step}
								onClick={() => goTo(id)}
							>
								<span>{i + 1}</span>
								<span>{STEP_LABELS[id]}</span>
							</button>
						</li>
					))}
				</ol>
			</nav>
			{errorFields.length > 0 || submitError ? <ErrorSummary summaryRef={summaryRef} errors={errors} submitError={submitError} onGoTo={goTo} /> : null}
			{loadError ? <ErrorState message={messageOf(loadError).text} requestId={messageOf(loadError).requestId} /> : null}
			<Section headingRef={headingRef} title={`Step ${index + 1} of ${STEPS.length}: ${STEP_LABELS[step]}`}>
				<div ref={bodyRef}>{body}</div>
			</Section>
			<ActionBar sticky>
				<Button intent="neutral" className={classes.back} onClick={back} disabled={index === 0 || create.isPending}>
					Back
				</Button>
				{step === "review" ? (
					<>
						<Button type="button" intent="neutral" pending={create.isPending} onClick={() => submit(false)}>
							Create
						</Button>
						<Button type="button" variant="filled" pending={create.isPending} onClick={() => submit(true)}>
							Create and start
						</Button>
					</>
				) : (
					<Button type="submit" variant="filled">
						Next
					</Button>
				)}
			</ActionBar>
		</form>
	);
}

interface ErrorSummaryProps {
	summaryRef: RefObject<HTMLDivElement | null>;
	errors: FieldErrors;
	submitError: { text: string; requestId: string } | null;
	onGoTo: (step: StepId) => void;
}

function ErrorSummary({ summaryRef, errors, submitError, onGoTo }: ErrorSummaryProps) {
	return (
		<Alert ref={summaryRef} tabIndex={-1} tone="error" title={submitError ? "The server was not created" : "Fix these before continuing"}>
			<Stack gap="sm">
				{submitError ? (
					<span>
						{submitError.text}
						{submitError.requestId ? ` (request ${submitError.requestId})` : ""}
					</span>
				) : null}
				<ul>
					{Object.entries(errors).map(([field, message]) => (
						<li key={field}>{message}</li>
					))}
				</ul>
				{submitError ? (
					<div>
						<Button intent="neutral" onClick={() => onGoTo("access")}>
							Review the details
						</Button>
					</div>
				) : null}
			</Stack>
		</Alert>
	);
}

function portsOf(values: WizardValues, roles: readonly PortRole[]): Partial<Record<PortRole, number>> {
	const ports: Partial<Record<PortRole, number>> = {};
	for (const role of PORT_ROLES) {
		if (roles.includes(role) && values.ports[role]) {
			ports[role] = Number(values.ports[role]);
		}
	}
	return ports;
}

/** The create request for `values`: empty optional fields are left out. */
export function buildBody(values: WizardValues, variables: StepContext["variables"] = []): CreateBody {
	const body: CreateBody = {
		name: values.name.trim(),
		host_id: values.hostId,
		game_id: values.gameId,
		is_private: values.isPrivate,
		eula_accepted: values.eulaAccepted,
	};
	if (values.sharedProfileId) {
		body.shared_profile_id = values.sharedProfileId;
	}
	if (values.password) {
		body.password = values.password;
	}
	if (values.adminPassword) {
		body.admin_password = values.adminPassword;
	}
	if (values.rconPassword) {
		body.rcon_password = values.rconPassword;
	}
	if (values.gameToken) {
		body.game_token = values.gameToken;
	}
	const chosen = variables.map(({ name }) => [name, (values.variables[name] ?? "").trim()]).filter(([, value]) => value);
	if (chosen.length > 0) {
		body.variables = Object.fromEntries(chosen);
	}
	for (const [name, text] of [
		["max_players", values.maxPlayers],
		["memory_min_mb", values.memoryMinMb],
		["memory_max_mb", values.memoryMaxMb],
	] as const) {
		if (text.trim()) {
			body[name] = Number(text);
		}
	}
	return body;
}
