/**
 * Some reporters wrap their whole report in a code fence, sometimes with more prose after the
 * closing fence. Any fences inside it then pair up with the wrong partner, so the prose renders
 * as code and the code renders as prose. Dropping the opening fence and the last fence in the
 * text removes the wrapper and leaves the inner fences paired correctly.
 */
export function unwrapCodeFence(source: string): string {
	const lines = source.replace(/^\s*\n/, "").split("\n");
	const isFence = (line: string) => /^\s*```\s*$/.test(line);
	if (!isFence(lines[0])) return source;
	let last = lines.length - 1;
	while (last > 0 && !isFence(lines[last])) last--;
	if (last === 0) return source;
	return [...lines.slice(1, last), ...lines.slice(last + 1)].join("\n");
}
