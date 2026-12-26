# Documentation style

Audience: anyone writing or reviewing docs.

## Rules

- Declare the audience in the first lines of every page.
- Lead with the outcome. Skip history and marketing language.
- Write US English; `just check-spelling` checks it. See [conventions](conventions.md#language).
- Write short sentences, active voice, present tense. Address the reader as "you" in instructions.
- Use task-oriented headings in sentence case, for example "Install the server".
- Give one command per fenced block and tag every block with a language (`bash`, `powershell`, `text`).
- Use relative links between docs. Every link must resolve, or the target is marked "coming soon".
- Use `-`, never an em dash. No emoji or badges.
- Avoid "simply", "just" and "obviously".
- Link to the source of truth instead of restating it.
- User docs describe tasks. Developer docs explain the why and where things live.
- Update the relevant index in the same merge request that adds a page.

## Placeholder secrets

Examples use placeholders only, such as `<token>` or `<password>`. Never write a realistic-looking key, token or password, even a fake one.

## Screenshots

Do not add images by hand. Regenerate them with `just screenshots`. See [screenshots.md](../screenshots.md).
