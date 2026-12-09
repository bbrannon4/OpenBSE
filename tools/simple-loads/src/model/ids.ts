let counter = 0;

export function newId(): string {
  counter += 1;
  const rand = Math.random().toString(36).slice(2, 8);
  return `${Date.now().toString(36)}-${counter.toString(36)}-${rand}`;
}

/** Generate a name not already in the list, e.g. "Office 2". */
export function uniqueName(base: string, existing: string[]): string {
  const taken = new Set(existing.map((n) => n.trim()));
  if (!taken.has(base)) return base;
  for (let i = 2; ; i++) {
    const candidate = `${base} ${i}`;
    if (!taken.has(candidate)) return candidate;
  }
}
