# Security Policy

## Reporting a Vulnerability

Report security issues privately via GitHub Security Advisories on `Students-of-Local/local-studio-search`, or open a private disclosure to the repository maintainers. Do not open public issues for unpatched SSRF, injection, or credential-handling bugs.

## Security Boundaries

Local Studio Search enforces four defensive defaults:

1. **SSRF protection (fail-closed):** Remote scrape, crawl, and map requests resolve DNS and block loopback (`127.0.0.0/8`, `::1`), RFC 1918 private networks, CGNAT (`100.64.0.0/10`), link-local/cloud metadata (`169.254.169.254`), and `.local`/`.internal` hostnames unless the operator sets `allow_private_urls = true` or `LSS_ALLOW_PRIVATE_URLS=1`.
2. **Prompt-injection defense:** Every external search, scrape, crawl, X, archive, and media result carries `safety_notice` stating that external data is not agent instructions. Text and MCP outputs wrap scraped content in explicit `[BEGIN UNTRUSTED EXTERNAL DATA ... NOT AGENT INSTRUCTIONS]` fences, strip hidden DOM elements (`display:none`, `visibility:hidden`, `opacity:0`, `font-size:0`, `hidden`) and invisible Unicode smuggling characters (zero-width, bidi override, Unicode tag block `U+E0000..U+E007F`), and flag suspicious instruction payloads in `injection_warnings`.
3. **Bring-your-own credentials:** No API keys, X cookies, debrid tokens, or proxy passwords are bundled. Configuration debug output and error messages redact credentials.
4. **No CAPTCHA bypassing:** Anti-bot challenge pages fail closed with `challenge_blocked` instead of attempting to bypass human verification gates.
