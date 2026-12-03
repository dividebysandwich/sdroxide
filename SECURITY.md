# Security Policy

## Overview

The SDR Oxide (sdroxide) project takes the security of its software, users, connected radio equipment, and supporting infrastructure seriously. We welcome contributions from security researchers and members of the amateur radio and open-source communities to help identify and remediate security vulnerabilities.

This policy establishes guidelines for reporting, investigating, remediating, and disclosing security vulnerabilities in SDR Oxide.

## Supported Versions

Security updates are prioritized for the latest stable release. Users are encouraged to maintain current versions of the software and its dependencies.

| Version | Security Support |
| --- | --- |
| Latest stable release | :white_check_mark: |
| Main development branch | :white_check_mark: Best effort |
| Previous releases | :x: |
| Unofficial builds and forks | :x: |

Security fixes may be backported to previous releases at the discretion of the project maintainers.

## Reporting a Vulnerability

If you discover a potential security vulnerability in SDR Oxide, please report it privately using GitHub's private vulnerability reporting feature:

https://github.com/dividebysandwich/sdroxide/security/advisories/new

If private vulnerability reporting is unavailable, please contact a project maintainer to establish a secure communication channel. If necessary, open a GitHub issue requesting a private security contact without disclosing vulnerability details.

**Do not disclose suspected vulnerabilities through public GitHub issues, pull requests, discussion forums, social media, or other public channels before coordinating with the project maintainers.**

When submitting a vulnerability report, please include as much of the following information as possible:

- A description of the vulnerability.
- Affected software versions, components, and operating systems.
- Affected radio hardware or interfaces, if applicable.
- Steps necessary to reproduce the vulnerability.
- Proof-of-concept code or supporting evidence, when available.
- Potential security impact and exploitation prerequisites.
- Suggested remediation or mitigation, if known.
- Relevant logs, screenshots, or diagnostic information, with sensitive information removed.

A complete report is appreciated but is not required to initiate an investigation.

## Scope

Security vulnerabilities within the scope of this policy include, but are not limited to:

- Remote or local arbitrary code execution.
- Authentication and authorization bypass.
- Unauthorized access to or control of connected radio equipment.
- Unauthorized initiation or manipulation of RF transmissions.
- Circumvention of software-enforced transmission restrictions or safety controls.
- Memory safety vulnerabilities, including those involving unsafe Rust code, native libraries, and foreign function interfaces.
- Improper validation of network traffic, RF-derived data, digital mode messages, or file inputs.
- Vulnerabilities in WebSocket, HTTP, API, and remote-control interfaces.
- Exposure or improper storage of credentials, tokens, and sensitive information.
- Path traversal and unauthorized filesystem access.
- Injection vulnerabilities.
- Denial-of-service vulnerabilities.
- Insecure default configurations.
- Cryptographic implementation weaknesses.
- Software supply chain and dependency vulnerabilities.
- Compromise of build, packaging, release, or software distribution mechanisms.

General software defects, feature requests, usability issues, and performance problems without a demonstrable security impact should be reported through the standard GitHub issue tracker.

## Vulnerability Response Process

The project maintainers will make reasonable efforts to respond to vulnerability reports according to the following targets:

| Activity | Target |
| --- | --- |
| Initial acknowledgment | Within 7 calendar days |
| Preliminary assessment and triage | Within 14 calendar days |
| Status updates | Every 14 calendar days while under active investigation |
| Remediation and coordinated disclosure | Within 90 calendar days, when feasible |

These timelines are objectives rather than guarantees. Actual response and remediation times may vary based on vulnerability severity, technical complexity, maintainer availability, and dependencies on third-party vendors.

Accepted vulnerabilities will be investigated, prioritized, and addressed based on their potential impact and exploitability. Reporters may be contacted for additional information or assistance validating a proposed fix.

If a report is determined to be invalid, a duplicate, or outside the scope of this policy, the maintainers will make reasonable efforts to explain that determination to the reporter.

## Vulnerability Severity

Vulnerabilities will be assessed using the Common Vulnerability Scoring System (CVSS), where appropriate, along with project-specific considerations such as:

- Potential for unauthorized remote access.
- Impact on confidentiality, integrity, and availability.
- Potential for unauthorized RF transmissions.
- Potential damage to connected radio equipment.
- Impact on operator safety and regulatory compliance.
- Exposure of user credentials or personal information.
- Exploitation prerequisites and likelihood of exploitation.
- Availability of practical mitigations.

Critical vulnerabilities and vulnerabilities known to be actively exploited will receive elevated priority.

## Coordinated Vulnerability Disclosure

SDR Oxide follows a coordinated vulnerability disclosure approach.

We request that researchers provide maintainers with a reasonable opportunity to investigate and remediate reported vulnerabilities before publishing technical details.

The project generally aims to coordinate disclosure within 90 calendar days of the initial report. Extensions may be mutually agreed upon when additional time is necessary to develop, validate, or distribute a remediation.

When appropriate, the project maintainers may:

- Publish a GitHub Security Advisory.
- Request a Common Vulnerabilities and Exposures (CVE) identifier.
- Release security patches or updated software versions.
- Publish mitigation and upgrade instructions.
- Publicly acknowledge the reporting researcher, with their permission.

## Responsible Security Research

Security researchers are encouraged to conduct testing in good faith and in a manner that minimizes risk to others.

Researchers should:

- Test only systems, software installations, and radio equipment they own or have explicit authorization to test.
- Conduct RF-related testing using controlled laboratory environments, simulated signals, dummy loads, or other appropriate isolation methods.
- Comply with applicable laws, radio licensing requirements, and spectrum regulations.
- Avoid interfering with legitimate radio communications.
- Avoid accessing, modifying, destroying, or disclosing another user's information.
- Avoid disrupting public services, production systems, or third-party infrastructure.
- Limit exploitation to the minimum necessary to demonstrate a vulnerability.
- Securely handle and transmit sensitive vulnerability information.

The project welcomes good-faith security research conducted in accordance with this policy. This policy does not authorize testing against third-party systems or activities that would otherwise violate applicable laws or regulations.

## Security Recommendations for Users

Users are encouraged to follow these security best practices when deploying SDR Oxide:

- Install software from official project release channels.
- Keep SDR Oxide, its dependencies, operating systems, and radio firmware updated.
- Avoid exposing remote-control interfaces directly to the public internet.
- Use trusted VPN connections or appropriately secured network gateways for remote operation.
- Restrict network access to authorized users and devices.
- Use strong, unique credentials wherever authentication is supported.
- Protect configuration files containing credentials or sensitive information.
- Run the application with the minimum operating system privileges necessary.
- Monitor connected radio equipment for unexpected behavior.
- Maintain independent hardware safety controls where unintended transmissions or equipment damage could occur.
- Verify release checksums when available.

## Researcher Recognition

The SDR Oxide project appreciates the contributions of security researchers who help improve the security of the software.

Researchers who responsibly disclose valid vulnerabilities may receive public acknowledgment in security advisories or release notes, subject to their consent.

The project does not guarantee monetary compensation or operate a formal bug bounty program unless explicitly announced.

## Policy Updates

This security policy may be updated periodically to reflect changes in the project, emerging security threats, and evolving security best practices.
