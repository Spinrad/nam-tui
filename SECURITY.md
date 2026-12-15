# Security

## Reporting a vulnerability

Never open a public issue for a security problem.

Use GitHub private security advisories:

https://github.com/Spinrad/nam-tui/security/advisories/new

Include the version, kernel, ALSA device, configuration and reproduction steps.
Supported versions are the latest stable release and the latest pre-release.
This is a personal project: you will get an answer as soon as possible, with no
guaranteed delay.

## Scope

The project handles real-time audio and opens ALSA devices. Memory-safety,
descriptor leaks, buffer overflows and local denial-of-service issues are taken
seriously.
