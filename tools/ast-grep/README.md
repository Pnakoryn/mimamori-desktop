# ast-grep rules

Copied from agent-loop `loop/ast-grep/<pack>/rules/` at 1f8bab2 (rules only; the pack tests stay
in agent-loop). Copies, not links: the template must work on its own, and a project may tune a
severity or drop a rule here. The root `sgconfig.yml` lists these `rules/` dirs; `make lint` runs
`ast-grep scan`. An extensionless bash script needs its name under `languageGlobs: bash:` in
`sgconfig.yml`, or the scan skips it. Silence one reviewed line with `# ast-grep-ignore: <rule-id>`.
