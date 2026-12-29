# Security documents — Dream Agent

[SECURITY.md](../SECURITY.md) at the repository root is the security
policy. It is the only place for:

- the current security status and design;
- what is enforced and what is not enforced yet;
- supported versions;
- how to report a vulnerability. Report privately, never in a
  public issue.

These documents cover single parts in more detail:

| Document | Covers |
|---|---|
| [SECURITY-AUDIT-1.0.md](SECURITY-AUDIT-1.0.md) | The 1.0.0 audit: findings, fixes, residual risks and how to run it again |
| [SANDBOX.md](SANDBOX.md) | The sandbox backends, what they enforce and what they do not |
| [MCP.md](MCP.md) | The MCP server and client, including Observe mode |
| [API.md](API.md) | The HTTP API: token authentication and exposing the port |
| [SKILLS.md](SKILLS.md) | Lua skills and their capabilities |
| [WASM.md](WASM.md) | WASM plugins and their sandbox |

The 1.0.1 security and correctness audit is recorded in
[CHANGELOG.md](../CHANGELOG.md).
