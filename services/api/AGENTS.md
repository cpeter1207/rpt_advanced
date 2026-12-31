# Controller API development

Follow the public controller quality baseline and the [verification procedure](QUALITY.md). Rebase onto main regularly and complete the full pull request gate before merge.

Keep public client behavior stable. Reuse the authenticated transport and private station channel. Keep device access, stored secrets and command receipts with the station. Use disposable credentials in process tests and value-free diagnostics. Do not enable a listener on a live station during development.
