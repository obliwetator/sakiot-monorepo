import {
	type Dirs,
	type IndividualFile,
	PATH_PREFIX_FOR_LOGGED_USERS,
} from "../../../Constants";

export interface AudioTreeRouteParams {
	session_id?: string;
}

export interface AudioTreeRouteState {
	expandedItems: string[];
	selectedItemId: string | null;
}

interface RecordingTreeEntry {
	expandedItems: string[];
	file: IndividualFile;
	itemId: string;
}

export function recordingFileDay(fileName: string): number {
	return new Date(Number(fileName.slice(0, 13))).getDate();
}

export function recordingTreeItemId(file: IndividualFile): string {
	return `recording-session:${encodeURIComponent(file.recording_session_id)}`;
}

export function recordingTreeItemPath(
	file: IndividualFile,
	guildId: string,
): string {
	return `${PATH_PREFIX_FOR_LOGGED_USERS}/${encodeURIComponent(guildId)}/audio/session/${encodeURIComponent(file.recording_session_id)}`;
}

function recordingEntries(data: Dirs[]): RecordingTreeEntry[] {
	const entries: RecordingTreeEntry[] = [];
	for (const directory of data) {
		for (const [monthKey, files] of Object.entries(directory.months)) {
			const month = Number(monthKey);
			for (const file of files ?? []) {
				const day = recordingFileDay(file.file);
				entries.push({
					expandedItems: [
						`${directory.year}`,
						`${directory.year}-${month}`,
						`${directory.year}-${month}-${day}`,
					],
					file,
					itemId: recordingTreeItemId(file),
				});
			}
		}
	}
	return entries;
}

// Expansion path to the topmost (newest) day actually present in the tree.
// Mirrors the render order: years desc, months desc, days desc.
export function topmostTreeExpansion(data: Dirs[]): string[] {
	const year = data[0];
	if (!year) return [];

	const topMonth = Object.keys(year.months)
		.map(Number)
		.sort((a, b) => b - a)[0];
	if (topMonth === undefined) return [`${year.year}`];

	const files = year.months[topMonth] ?? [];
	let topDay: number | undefined;
	for (const file of files) {
		const day = recordingFileDay(file.file);
		if (topDay === undefined || day > topDay) topDay = day;
	}

	const ids = [`${year.year}`, `${year.year}-${topMonth}`];
	if (topDay !== undefined) ids.push(`${year.year}-${topMonth}-${topDay}`);
	return ids;
}

export function audioTreeRouteState(
	data: Dirs[],
	params: AudioTreeRouteParams,
): AudioTreeRouteState {
	const sessionId = params.session_id?.trim();
	const selected = sessionId
		? recordingEntries(data).find(
				(entry) => entry.file.recording_session_id === sessionId,
			)
		: undefined;

	return {
		expandedItems: selected?.expandedItems ?? topmostTreeExpansion(data),
		selectedItemId: selected?.itemId ?? null,
	};
}

export function recordingTreeRoutes(
	data: Dirs[],
	guildId: string,
): ReadonlyMap<string, string> {
	const routes = new Map<string, string>();
	for (const entry of recordingEntries(data)) {
		routes.set(entry.itemId, recordingTreeItemPath(entry.file, guildId));
	}
	return routes;
}
