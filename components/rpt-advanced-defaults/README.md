# RPT Advanced shipped defaults

The architecture-independent `rpt-advanced-defaults` package installs
`/usr/share/rpt-advanced/factory-defaults-v1.json`. This is the catalog for
new sites, explicit resets, and new port and member presets. It contains
no site-specific configuration, credentials, equipment assignments, service
hooks, or maintainer scripts. Changing or removing the package does not
change the accepted controller configuration or restart any service. The
controller reads the current catalog on the next relevant operation.

For a new port with an effective Station Callsign and no inherited ID, the
catalog supplies a station ID that normally sends Morse once, then speaks the
callsign once. A port may inherit its callsign from the site; no protocol-account
callsign is used. The existing interruption fallback is Morse-only and may
repeat the callsign once for each segment. Existing ports and IDs are unchanged.

Edit `defaults/factory-defaults-v1.json` and open a pull request. After the
quality gate passes and the change is merged, tag the validated revision
with the next `vMAJOR.MINOR.PATCH` version. The release workflow builds only
the defaults package, publishes checksums and corresponding source, and can
refresh the project’s signed APT index. It does not rebuild the controller.

To build locally, run `bash build-package.sh 1.0.0-1 /path/to/output`.
On Debian 13, run `bash tests/package-smoke.sh` to exercise install,
upgrade, purge, and reinstall against a disposable package database.

After first transitioning to a compatible controller release, a normal APT
upgrade can select a newer compatible defaults package without upgrading
the controller itself. If the site requires a specific catalog version, use
a normal APT version selection or pin.


New sites use neutral digital gain and EQ trims, a -23 LUFS AGC target,
a -24 dBFS RMS compressor threshold and +5 dB compressor makeup,
and -10.5 dBFS multiband/peak limits (peak limiting enabled). The receive band
is 50–6000 Hz; transmit is 300–3000 Hz. The receive CTCSS filter notches only
a known decoded tone; it does not enable a tone access gate. Compressor
and multiband activation, source levels, ducking, and physical mixer
calibration are not redefined. The 1 kHz offline FFmpeg equal-peak reference
was +4.66 dB makeup (-10.500 dBFS in, -10.497 dBFS out). Shipped +5 dB
intentionally gave -10.157 dBFS before the limiter and -10.506 dBFS after it
with the same 48 kHz, 1 kHz test tone. This gives the limiter a small amount
of work near its
ceiling.

Choose USB simplex or USB repeater for common RIM, URI/URIx and UCI120
installations. The presets use inverted carrier detect and the interface's
standard logical CTCSS input (no connector pin number is entered), use physical COS
without a VAD gate, leave the
separate CTCSS gate and DSP transmit encoder off, and disable emphasis for
already-shaped audio. Enable a tone gate/encoder only if wired and
commissioned, and enable emphasis for flat paths only as needed. Neither
preset selects a sound device, enables PTT, chooses a tone or frequency, or
assigns a GPIO for a vendor-specific feature. The generic simplex/repeater
and SA818 choices are unchanged.

References: [AllStarLink SimpleUSB audio and signaling](https://allstarlink.github.io/config/simpleusb_conf/),
[Repeater-Builder RIM-Lite v2 schematic](https://www.repeater-builder.com/products/RIM_pdfs/RB_RIM_Lite_v2.pdf),
[DMK URIx data sheet](https://ww.dmkeng.com/images/URIx%20Data%20Sheet.pdf) and
[AllScan UCI120 setup](https://www.allscan.info/products/uci120/).
