import { useEffect, useState } from "preact/hooks";
import { api } from "../api/client";
import { useAppState, useDispatch } from "../state/context";
import { deleteAllTriageSites } from "../state/effects";
import type { AppError, TriageSitesSummary } from "../state/store";

// How much disk the triage Playground sites take, with a button to delete them all. The
// confirmation is a native dialog shown by the Rust side.
export function TriageSitesField({ open }: { open: boolean }) {
	const dispatch = useDispatch();
	const generation = useAppState().triageSitesGeneration;
	const [summary, setSummary] = useState<TriageSitesSummary | null>(null);
	const [deleting, setDeleting] = useState(false);
	const [error, setError] = useState<string | null>(null);

	// `generation` re-reads the summary after any site deletion.
	useEffect(() => {
		if (!open) return;
		let cancelled = false;
		setError(null);
		api.getTriageSitesSummary().then(
			(s) => {
				if (!cancelled) setSummary(s);
			},
			(e: AppError) => {
				if (!cancelled) setError(e.message || "Couldn't read the triage sites");
			},
		);
		return () => {
			cancelled = true;
		};
	}, [open, generation]);

	const onDelete = () => {
		setDeleting(true);
		setError(null);
		deleteAllTriageSites(dispatch)
			.catch((e: AppError) => setError(e.message || "Failed to delete triage sites"))
			.finally(() => setDeleting(false));
	};

	const count = summary?.count ?? 0;

	return (
		<fieldset class="radio-field">
			<legend>Triage sites</legend>
			<div class="settings-row">
				<span class="settings-row-status">
					{summary == null
						? "…"
						: count === 0
							? "None"
							: `${count} ${count === 1 ? "site" : "sites"}, ${summary.size}`}
				</span>
				<button
					type="button"
					class="button button-danger"
					onClick={onDelete}
					disabled={deleting || count === 0}
				>
					{deleting ? "Deleting…" : "Delete all"}
				</button>
			</div>
			{error ? <div class="error">{error}</div> : null}
		</fieldset>
	);
}
