import {
  Activity, ArrowDown, ArrowDownToLine, ArrowLeft, ArrowUp, AudioLines, CalendarClock, Cable,
  CircleHelp, Cpu, FileAudio, FolderOpen, House, KeyRound, Link2, LockKeyhole, LogIn, LogOut, Menu,
  MessageSquare, Mic, MicOff, Monitor, MoreHorizontal, Network, Pause, Play, Plug, Plus, Radio,
  RefreshCw, RotateCcw, Save, Search, Send, Settings, Shield, SlidersHorizontal, Trash2, Unplug,
  Upload, UserRound, Users, X,
} from 'lucide-react';
import './icons.css';

const glyphs = {
  home: House, menu: Menu, more: MoreHorizontal, back: ArrowLeft, settings: Settings,
  configure: Settings, preferences: SlidersHorizontal, application: SlidersHorizontal,
  general: SlidersHorizontal, metadata: SlidersHorizontal, security: Shield, role: Shield, roles: Shield,
  'user-groups': Users, groups: Users, group: Users, accounts: Users, users: Users, user: UserRound,
  credentials: KeyRound, keys: KeyRound, 'api-keys': KeyRound, 'sign-in': LogIn,
  'sign-out': LogOut, lock: LockKeyhole, radio: Radio, automation: CalendarClock, equipment: Cable,
  'config-automation': CalendarClock, 'config-equipment': Cable, 'config-general': SlidersHorizontal,
  'config-radio': Radio, 'config-accounts': Network, 'group-rig': Radio, 'group-transmit': AudioLines,
  'group-receive': AudioLines, resources: Activity, diagnostics: Activity, device: Cpu, devices: Cpu,
  input: AudioLines, receive: AudioLines, transmit: Mic, 'tx-audio': AudioLines, 'rx-audio': AudioLines,
  connect: Plug, 'connect-permanent': Link2, disconnect: Unplug, 'disconnect-all': Unplug,
  connections: Network, 'peer-audio': AudioLines, edit: Settings, search: Search, add: Plus,
  upload: Upload, download: ArrowDownToLine, save: Save, reset: RotateCcw, discard: X, close: X,
  cancel: X, remove: Trash2, delete: Trash2, refresh: RefreshCw, up: ArrowUp, down: ArrowDown,
  messages: MessageSquare, 'voice-messaging': MessageSquare, play: Play, pause: Pause, resume: Play,
  send: Send, deposit: FileAudio, record: Mic, mute: MicOff, stop: X, folder: FolderOpen,
  display: Monitor, help: CircleHelp, management: Cpu, network: Network, clock: CalendarClock, services: Activity,
};

/** Icons supplement the control label and are ignored by assistive technology. */
export function ControlIcon({ name }) {
  const Glyph = Object.hasOwn(glyphs, name) ? glyphs[name] : undefined;
  return Glyph ? <Glyph className="control-icon" aria-hidden="true" focusable="false" /> : null;
}
