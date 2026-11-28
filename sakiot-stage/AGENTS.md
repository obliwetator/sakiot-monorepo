# Frontend agent guidance

## Visual verification

- Use Playwright as the canonical browser harness for frontend behavior and visual checks.
- Run commands from `sakiot-stage/`.
- Use `bunx playwright test` for the complete desktop/mobile suite. Narrow by file or `--grep` while investigating, then rerun the relevant complete suite.
- Tests must use mocked/local APIs. Never point Playwright at production services or mutate production data.
- Exercise both `desktop-chromium` and `mobile-chromium` unless the behavior is intentionally viewport-specific.
- CI runs `bun run test:e2e:ci`, which excludes tests tagged `@visual`. Run visual tests manually only when visual review is requested.
- On a screenshot failure, inspect the expected, actual, and diff PNGs with a vision-capable image tool. Inspect the Playwright trace when interaction or timing may explain the result.
- Treat screenshot drift as a possible product regression. Do not run `--update-snapshots` merely to make a test pass.
- Update committed screenshot baselines only after the changed rendering has been reviewed and explicitly accepted.
- Treat hard-coded color, spacing, and geometry assertions as product requirements until proven stale. Diagnose the component and migration diff before changing the assertion.
- Prefer semantic assertions such as role, accessible state, visibility, focus, and interaction outcome. Use exact pixels or computed colors only when appearance itself is the requirement.
- Report viewport, failing assertion, expected/actual difference, artifact paths, and whether the evidence indicates a regression, stale baseline, or environment issue.
- Preserve `test-results/` and traces long enough for review. They are generated artifacts and must not be committed.

## Deterministic tests

- A test passes or fails the same way on every run, on any machine and under any load. A test that fails once and passes on retry is a failing test. CI keeps one retry only so Playwright can label the flake, and `failOnFlakyTests` fails the run on it.
- Never rerun CI to get past a flake, and never hide one with more retries, a longer timeout or a sleep. Find what the test races, and order the check after the event that guarantees it.
- Read what a mock recorded (a `saved` or `requests` array its route handler fills) only after something that recorded request causes. UI rendered from the response, such as a success notice or a refetched list, is enough, because handlers record before they fulfill.
- An optimistic update is not enough. Mutations with `onQueryStarted`, such as `setPermissionRule`, `setKeepAllowance` and `setGuildLimits`, change the page before the request reaches the mock. Start `apiAnswered(page, method, path)` before the action and await it before reading the mock.
- Never let a result depend on how fast the machine runs. Do not sleep (`page.waitForTimeout`) to wait for something; wait for what causes it.
- A sleep may only give correct code a chance to do something it never does, such as send a request that must not exist. If correct code can act within the window at all (a poll, a periodic correction), drive time with `page.clock`, or derive the bound from the time that actually passed.
- To show a timer does not fire, pause the clock (`page.clock.pauseAt`) and wait with `untilPaused`, which advances it only by animation frames. A paused clock without it also stops the store and React from rendering.
- Test an interval or a delay as a pure function in a unit test (as `jobPollingInterval` is) rather than by timing a browser.
- Before calling a flake fixed, make it fail on demand, for example by delaying the mock's handler, and show that the fix passes the same run. Then run the spec with `--repeat-each` while the machine is loaded.

## Scrolling

- The page never scrolls: the frame under the navbar clips, and each component scrolls in a window of its own. Every e2e test fails if content overflows the frame or the document.
- Build pages on `Page`, which pins the title and gives the rest its own window. Give any list or table that can grow a `ScrollRegion`.
- Anything hand-written with `overflow-auto` must also be `relative`. Otherwise the hidden inputs of radios and switches escape into the document and focusing one moves the whole app.

## Common commands

```bash
bun run test:e2e:ci
bunx playwright test
bunx playwright test e2e/admin-cooldowns.spec.ts --grep "visual baseline"
bunx playwright show-trace test-results/<test-name>/trace.zip
```

If Chromium is absent, report the environment gap. Installation command:

```bash
bunx playwright install --with-deps chromium
```
