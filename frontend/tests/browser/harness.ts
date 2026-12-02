// Results for tests/browser/run.mjs: collect checks, then write them into the
// page as JSON for the runner to read from the dumped DOM.
export interface Result {
  name: string;
  ok: boolean;
  detail?: string;
}

const results: Result[] = [];

export function check(name: string, ok: boolean, detail?: unknown): void {
  results.push({ name, ok, detail: ok ? undefined : String(detail ?? "") });
}

export function finish(): void {
  const pre = document.createElement("pre");
  pre.id = "rast-test-result";
  pre.textContent = JSON.stringify(results);
  document.body.append(pre);
}
