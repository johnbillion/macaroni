import { useEffect, useRef } from "preact/hooks";
import { useShortcut } from "../shortcuts";
import { useAppState, useDispatch } from "../state/context";
import { buildReportsQuery, cancelPendingReportsLoad, loadReports } from "../state/effects";
import { CLOSED_STATES, OPEN_STATES, SEVERITY_FACETS, type StateFacet } from "../state/filters";
import type { AssetRef, AssigneeOption, AsyncState, InboxRef, TeamMember } from "../state/store";
import { AssetIdentifier } from "./AssetIdentifier";
import { SeverityMeter } from "./SeverityMeter";

export function Sidebar() {
	const state = useAppState();
	const dispatch = useDispatch();
	const handle = state.filters.programHandle;
	const assets: AsyncState<AssetRef[]> | undefined = handle
		? state.assetsByProgram[handle]
		: undefined;
	const seenAssignees = handle ? (state.assigneeOptionsByProgram[handle] ?? []) : [];
	const members = handle ? state.teamMembersByProgram[handle] : undefined;
	const memberList = members?.status === "ready" ? members.data.members : [];
	const assigneeOptions = buildAssigneeOptions(seenAssignees, memberList);
	const inboxes: AsyncState<InboxRef[]> | undefined = handle
		? state.inboxesByProgram[handle]
		: undefined;
	const stateOptions = handle ? state.statesByProgram[handle] : undefined;
	// Until the options load, every state is shown rather than none.
	const presentStates = stateOptions?.status === "ready" ? new Set(stateOptions.data) : null;
	const openStates = presentStates
		? OPEN_STATES.filter((f) => presentStates.has(f.key))
		: OPEN_STATES;
	const closedStates = presentStates
		? CLOSED_STATES.filter((f) => presentStates.has(f.key))
		: CLOSED_STATES;
	const locked = state.selectedReportIds.size > 0;
	const searchRef = useSearchShortcut(locked);
	return (
		<aside class={`side${locked ? " side-locked" : ""}`} aria-disabled={locked}>
			<form
				class="side-search"
				onSubmit={(e) => {
					e.preventDefault();
					const query = buildReportsQuery(state);
					if (!query) return;
					cancelPendingReportsLoad();
					loadReports(dispatch, query);
				}}
			>
				<div class="search-box">
					<input
						ref={searchRef}
						type="search"
						placeholder="search"
						value={state.filters.search}
						autoComplete="off"
						autoCorrect="off"
						autoCapitalize="off"
						spellcheck={false}
						onInput={(e) => dispatch({ type: "SEARCH_SET", search: e.currentTarget.value })}
					/>
				</div>
				<label class="facet search-option">
					<input
						type="checkbox"
						class="cb"
						checked={state.filters.searchWholeWords}
						onChange={(e) =>
							dispatch({ type: "SEARCH_WHOLE_WORDS_SET", wholeWords: e.currentTarget.checked })
						}
					/>
					Match whole words only
				</label>
			</form>

			<AssetSection key={`asset-${handle ?? "none"}`} state={assets} />

			<div class="side-section">
				<div class="side-h">
					<span>State</span>
				</div>

				{openStates.length > 0 && <StateFacetGroup heading="Open" facets={openStates} />}
				{closedStates.length > 0 && <StateFacetGroup heading="Closed" facets={closedStates} />}
			</div>

			<AssigneeSection key={`assignee-${handle ?? "none"}`} options={assigneeOptions} />

			<InboxSection key={`inbox-${handle ?? "none"}`} state={inboxes} />

			<SeveritySection />
		</aside>
	);
}

// Focusing the search box selects any existing text, so typing replaces it. Inert while the sidebar
// is locked in multi-select mode, matching the pointer-events lockout.
function useSearchShortcut(locked: boolean) {
	const ref = useRef<HTMLInputElement>(null);
	useShortcut(
		"focusSearch",
		() => {
			ref.current?.focus();
			ref.current?.select();
		},
		!locked,
	);
	return ref;
}

function useIndeterminate(allChecked: boolean, someChecked: boolean) {
	const ref = useRef<HTMLInputElement>(null);
	useEffect(() => {
		if (ref.current) ref.current.indeterminate = !allChecked && someChecked;
	}, [allChecked, someChecked]);
	return ref;
}

function StateFacetGroup({ heading, facets }: { heading: string; facets: StateFacet[] }) {
	const state = useAppState();
	const dispatch = useDispatch();
	const checked = new Set(state.filters.states);
	const groupKeys = facets.map((f) => f.key);
	const allChecked = groupKeys.every((k) => checked.has(k));
	const someChecked = groupKeys.some((k) => checked.has(k));
	const parentRef = useIndeterminate(allChecked, someChecked);

	const toggleAll = () => {
		const next = someChecked
			? state.filters.states.filter((k) => !groupKeys.includes(k))
			: [...new Set([...state.filters.states, ...groupKeys])];
		dispatch({ type: "STATES_SET", states: next });
	};
	const toggleOne = (key: string) => {
		const next = checked.has(key)
			? state.filters.states.filter((k) => k !== key)
			: [...state.filters.states, key];
		dispatch({ type: "STATES_SET", states: next });
	};

	return (
		<div class="cb-group">
			<label class="check-h">
				<input
					ref={parentRef}
					type="checkbox"
					class="cb"
					checked={allChecked}
					onChange={toggleAll}
				/>
				{heading}
			</label>
			{facets.map((f) => (
				<label key={f.key} class="facet">
					<input
						type="checkbox"
						class="cb"
						checked={checked.has(f.key)}
						onChange={() => toggleOne(f.key)}
					/>
					<span class={`swatch ${f.swatch}`} /> {f.label}
				</label>
			))}
		</div>
	);
}

function SeveritySection() {
	const state = useAppState();
	const dispatch = useDispatch();
	const checked = new Set(state.filters.severities);
	const keys = SEVERITY_FACETS.map((f) => f.key);
	const allChecked = keys.every((k) => checked.has(k));
	const someChecked = keys.some((k) => checked.has(k));
	const parentRef = useIndeterminate(allChecked, someChecked);

	const toggleAll = () => {
		dispatch({ type: "SEVERITIES_SET", severities: someChecked ? [] : keys });
	};
	const toggleOne = (key: string) => {
		const next = checked.has(key)
			? state.filters.severities.filter((k) => k !== key)
			: [...state.filters.severities, key];
		dispatch({ type: "SEVERITIES_SET", severities: next });
	};

	return (
		<div class="side-section">
			<div class="side-h">
				<label class="check-h">
					<input
						ref={parentRef}
						type="checkbox"
						class="cb"
						checked={allChecked}
						onChange={toggleAll}
					/>
					Severity
				</label>
			</div>
			{SEVERITY_FACETS.map((f) => (
				<label key={f.key} class="facet">
					<input
						type="checkbox"
						class="cb"
						checked={checked.has(f.key)}
						onChange={() => toggleOne(f.key)}
					/>
					<SeverityMeter rating={f.rating} showLabel />
				</label>
			))}
		</div>
	);
}

function AssetSection({ state }: { state: AsyncState<AssetRef[]> | undefined }) {
	if (!state || state.status !== "ready") {
		return (
			<div class="side-section">
				<div class="side-h">
					<label class="check-h">
						<input type="checkbox" class="cb" disabled />
						Asset
					</label>
				</div>
				{!state || state.status === "idle" || state.status === "loading" ? (
					<div class="facet facet-muted">Loading…</div>
				) : (
					<div class="facet facet-muted">Couldn't load assets</div>
				)}
			</div>
		);
	}
	const visible = state.data
		.slice()
		.sort((a, b) =>
			assetSortKey(a.asset_identifier).localeCompare(assetSortKey(b.asset_identifier)),
		);
	return <AssetSectionReady assets={visible} />;
}

function assetSortKey(identifier: string): string {
	return identifier.replace(/^[^\p{L}\p{N}]+/u, "").toLowerCase();
}

// System/bot accounts (HackerOne's automation users) that are never real assignees — excluded
// from the picker by username prefix.
function isSystemUser(username: string): boolean {
	return username.startsWith("auto-") || username.startsWith("h1_");
}

// Combine the full program member list (all staff, fetched for activity-log staff detection) with
// the assignees actually seen on reports. Users come from both sources — members give the complete
// roster, seen options supply friendlier display names where available — while groups only ever
// come from report data, since the API has no endpoint to enumerate them. Deduped by token value
// (username / group name) and sorted by label.
function buildAssigneeOptions(seen: AssigneeOption[], members: TeamMember[]): AssigneeOption[] {
	const byValue = new Map<string, AssigneeOption>();
	for (const option of seen) {
		if (option.type === "user" && isSystemUser(option.value)) continue;
		// Seen users are labelled by display name; append the username so the list reads the
		// same whichever source a person came from.
		const label =
			option.type === "user" && option.label !== option.value
				? `${option.label} (${option.value})`
				: option.label;
		byValue.set(option.value, { ...option, label });
	}
	for (const member of members) {
		if (isSystemUser(member.username) || byValue.has(member.username)) continue;
		byValue.set(member.username, {
			type: "user",
			value: member.username,
			label: member.username,
			profile_picture_url: null,
		});
	}
	return [...byValue.values()].sort((a, b) =>
		a.label.localeCompare(b.label, undefined, { sensitivity: "base" }),
	);
}

// A native <select> — fully keyboard- and screen-reader-accessible out of the box, unlike a
// hand-rolled combobox, and unlike <datalist> it actually renders in the macOS WKWebView. Option
// values are the API filter tokens (username for users, name for groups); users and groups are
// split into <optgroup>s for clarity.
function AssigneeSection({ options }: { options: AssigneeOption[] }) {
	const state = useAppState();
	const dispatch = useDispatch();
	const token = state.filters.assignees[0] ?? "";
	const users = options.filter((o) => o.type === "user");
	const groups = options.filter((o) => o.type === "group");
	// A token persisted from a previous session might no longer be in the accumulated options;
	// keep it selectable so the control reflects the active filter rather than silently blanking.
	const orphan = token && !options.some((o) => o.value === token) ? token : null;

	return (
		<div class="side-section">
			<div class="side-h">
				<span>Assignee</span>
			</div>
			<select
				class="assignee-select"
				value={token}
				onChange={(e) => {
					const value = e.currentTarget.value;
					dispatch({ type: "ASSIGNEES_SET", assignees: value ? [value] : [] });
				}}
			>
				<option value="">Any</option>
				{orphan ? <option value={orphan}>{orphan}</option> : null}
				{users.length > 0 ? (
					<optgroup label="Users">
						{users.map((o) => (
							<option key={o.value} value={o.value}>
								{o.label}
							</option>
						))}
					</optgroup>
				) : null}
				{groups.length > 0 ? (
					<optgroup label="Groups">
						{groups.map((o) => (
							<option key={o.value} value={o.value}>
								{o.label}
							</option>
						))}
					</optgroup>
				) : null}
			</select>
		</div>
	);
}

function InboxSection({ state }: { state: AsyncState<InboxRef[]> | undefined }) {
	if (!state || state.status !== "ready") {
		return (
			<div class="side-section">
				<div class="side-h">
					<label class="check-h">
						<input type="checkbox" class="cb" disabled />
						Inbox
					</label>
				</div>
				{!state || state.status === "idle" || state.status === "loading" ? (
					<div class="facet facet-muted">Loading…</div>
				) : (
					<div class="facet facet-muted">Couldn't load inboxes</div>
				)}
			</div>
		);
	}
	// Not every program uses inboxes; with none to filter on the section has nothing to say.
	if (state.data.length === 0) return null;
	return <InboxSectionReady inboxes={state.data} />;
}

function InboxSectionReady({ inboxes }: { inboxes: InboxRef[] }) {
	const state = useAppState();
	const dispatch = useDispatch();
	const selected = state.filters.inboxes;
	const allIds = inboxes.map((i) => i.id);
	const checked = new Set<string>(selected);
	const allChecked = allIds.every((k) => checked.has(k));
	const someChecked = allIds.some((k) => checked.has(k));
	const parentRef = useIndeterminate(allChecked, someChecked);

	const toggleAll = () => {
		dispatch({ type: "INBOXES_SET", inboxes: someChecked ? [] : allIds });
	};
	const toggleOne = (id: string) => {
		const next = checked.has(id) ? selected.filter((k) => k !== id) : [...selected, id];
		dispatch({ type: "INBOXES_SET", inboxes: next });
	};

	return (
		<div class="side-section">
			<div class="side-h">
				<label class="check-h">
					<input
						ref={parentRef}
						type="checkbox"
						class="cb"
						checked={allChecked}
						onChange={toggleAll}
					/>
					Inbox
				</label>
			</div>
			{inboxes.map((inbox) => (
				<label key={inbox.id} class="facet">
					<input
						type="checkbox"
						class="cb"
						checked={checked.has(inbox.id)}
						onChange={() => toggleOne(inbox.id)}
					/>
					<span>{inbox.name}</span>
				</label>
			))}
		</div>
	);
}

function AssetSectionReady({ assets }: { assets: AssetRef[] }) {
	const state = useAppState();
	const dispatch = useDispatch();
	const selected = state.filters.assets;
	const checked = new Set<string>(selected);
	const allChecked = assets.length > 0 && assets.every((a) => checked.has(a.id));
	const someChecked = assets.some((a) => checked.has(a.id));
	const parentRef = useIndeterminate(allChecked, someChecked);

	const toggleAll = () => {
		dispatch({ type: "ASSETS_SET", assets: someChecked ? [] : assets.map((a) => a.id) });
	};
	const toggleOne = (id: string) => {
		const next = checked.has(id) ? selected.filter((k) => k !== id) : [...selected, id];
		dispatch({ type: "ASSETS_SET", assets: next });
	};

	return (
		<div class="side-section">
			<div class="side-h">
				<label class="check-h">
					<input
						ref={parentRef}
						type="checkbox"
						class="cb"
						checked={allChecked}
						onChange={toggleAll}
						disabled={assets.length === 0}
					/>
					Asset
				</label>
			</div>
			{assets.length === 0 ? (
				<div class="facet facet-muted">No assets</div>
			) : (
				assets.map((asset) => (
					<label key={asset.id} class="facet facet-asset">
						<input
							type="checkbox"
							class="cb"
							checked={checked.has(asset.id)}
							onChange={() => toggleOne(asset.id)}
						/>
						<span>
							<AssetIdentifier identifier={asset.asset_identifier} />
						</span>
					</label>
				))
			)}
		</div>
	);
}
