- Motion Canvas: asking for the status or result of a long render no longer times out while its
  finished frames are being checked. The job reads as `rendering` until the check ends, and the
  outcome is kept for the next question.
- When a provider can no longer take a command, the error says why: the connection ended, it was
  replaced or removed, its capabilities changed, or it does not offer that command any more.
