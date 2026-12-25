import { useQuery } from "@tanstack/react-query";
import { useEffect, useState } from "react";
import { Stack } from "@/components/layout";
import { Alert, Button, Text, TextField } from "@/components/ui";
import { describeError } from "@/lib/api/describeError";
import { queryKeys } from "@/lib/api/keys";
import { MIN_LOOKUP_CHARS, type PersonMatch, peopleApi } from "./api";
import classes from "./People.module.css";

const SEARCH_DELAY_MS = 250;

export interface UserPickerProps {
	label: string;
	value: PersonMatch | null;
	onChange: (person: PersonMatch | null) => void;
	hint?: string;
}

function useDebounced(text: string): string {
	const [settled, setSettled] = useState(text);
	useEffect(() => {
		const timer = setTimeout(() => setSettled(text), SEARCH_DELAY_MS);
		return () => clearTimeout(timer);
	}, [text]);
	return settled;
}

/** Finds an account by display name through the lookup route, which returns only ids and names, and lets one be chosen. */
export function UserPicker({ label, value, onChange, hint }: UserPickerProps) {
	const [text, setText] = useState("");
	const search = useDebounced(text.trim());
	const enabled = search.length >= MIN_LOOKUP_CHARS && value === null;
	const results = useQuery({ queryKey: queryKeys.people.lookup(search), queryFn: () => peopleApi.lookup(search), enabled, retry: false, staleTime: 30_000 });

	if (value) {
		return (
			<Stack direction="row">
				<span>
					{label}: <strong>{value.display_name}</strong>
				</span>
				<Button
					intent="neutral"
					onClick={() => {
						onChange(null);
						setText("");
					}}
				>
					Change
				</Button>
			</Stack>
		);
	}
	return (
		<Stack gap="sm">
			<TextField
				label={label}
				value={text}
				autoComplete="off"
				spellCheck={false}
				hint={hint ?? `Type at least ${MIN_LOOKUP_CHARS} letters of the person's name`}
				onChange={(event) => setText(event.target.value)}
			/>
			{results.isError ? <Alert tone="error">{describeError(results.error).message}</Alert> : null}
			{enabled && results.isSuccess && search === text.trim() ? (
				results.data.length === 0 ? (
					<Text role="status">Nobody matches "{search}"</Text>
				) : (
					<ul className={classes.results} aria-label={`${label} results`}>
						{results.data.map((person) => (
							<li key={person.id}>
								<Button intent="neutral" onClick={() => onChange(person)}>
									{person.display_name}
								</Button>
							</li>
						))}
					</ul>
				)
			) : null}
		</Stack>
	);
}
