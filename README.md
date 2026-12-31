# rpt_advanced

rpt_advanced is a repeater controller with AllStarLink linking, station IDs,
courtesy tones, announcements, and scheduled links. It supports half-duplex
and full-duplex radio systems.
It can read site meters, control GPIO outputs and cooling fans, and play alarms.

Run it as a standalone Linux service. The experimental Asterisk module is
retired. USBRadioPlus for Asterisk and ASL3 is a separate product.
Debian 13 on 64-bit Raspberry Pi and Intel/AMD PCs is supported.

Start with the [installation guide](doc/install.md). It covers package and
source installation, setup, checks, upgrades, and switching controllers.

- [Configuration reference](doc/configuration.md): settings and examples.
- [Radio operation](doc/implementation-status.md): IDs, tones, and announcements.
- [AllStarLink operation](doc/allstarlink-status.md): links and DTMF commands.
- [EchoLink operation](doc/echolink.md): accounts, direct or Proxy service, and calls.

This is alpha software. Test receive audio, transmit audio, PTT, IDs, and links
before placing a repeater in service.

Developer guides cover [quality checks](QUALITY.md), [testing](doc/testing.md),
and [architecture](doc/architecture/README.md).

Library API references cover the [PCM ring](https://cpeter1207.github.io/rpt_advanced/components/rate_adjusting_pcm_ring/),
[controller API](https://cpeter1207.github.io/rpt_advanced/components/librptadvcontrollerapi/),
[status](https://cpeter1207.github.io/rpt_advanced/components/librptadvstatus/),
[schedule](https://cpeter1207.github.io/rpt_advanced/components/librptadvschedule/), and
[template](https://cpeter1207.github.io/rpt_advanced/components/librptadvtemplate/) libraries.

## License

The project source is available under the [GNU General Public License version
2](COPYING), or any later version at your option. Distributions of builds
that incorporate Apache-2.0 code use the GPLv3 option for the combined work.
Third-party code, independently shipped codec backends, and voice assets
retain the terms and notices identified in [Debian
copyright](debian/copyright). The release provides the matching project
source and build instructions.
