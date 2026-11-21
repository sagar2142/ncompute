# ADR-0005: Device identity via self-generated keys pinned by the control plane

- Status: accepted
- Date: 2026-11-21
- Owners: security, networking

## Context
Peers must authenticate each other over QUIC, and the control plane must authenticate
agents, without running a full PKI in v1.

## Decision
- On first start each agent generates an ECDSA P-256 key pair and a self-signed X.509
  certificate (`rcgen`).
- Identity = SHA-256 of the SubjectPublicKeyInfo (the SPKI fingerprint).
- Registration, done under an authenticated user session, binds `device_id ↔ fingerprint` in
  the control plane.
- QUIC peers use a custom rustls verifier. It accepts a peer only if the fingerprint matches
  the one the control plane returned for the expected device id, and only for devices that
  share a room.
- Agent → control plane: a challenge–response signature mints a short-lived device token.

## Consequences
Rotating a key means re-registering; the old fingerprint is revoked. A compromised control
plane could pin the wrong fingerprint. That residual risk is in the threat model, and
owner-signed membership will mitigate it later.

## Alternatives considered
A control-plane CA issuing device certificates. Deferred: it adds a CSR flow and CA key
custody. It can be layered on later, because the verifier already checks a pinned SPKI.
