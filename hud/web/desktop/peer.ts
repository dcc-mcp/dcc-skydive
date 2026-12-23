/**
 * Microphone and peer-connection plumbing for a live call.
 *
 * Everything is injected so the negotiation can be tested without a browser:
 * the renderer creates the offer, Rust hands it to Codex, and the answer comes
 * back through the `live_call_start` command.
 */

export interface AudioTrackLike {
  enabled: boolean;
  stop: () => void;
  kind?: string;
}

export interface MediaStreamLike {
  getAudioTracks: () => AudioTrackLike[];
  getTracks?: () => AudioTrackLike[];
}

export interface DataChannelLike {
  readyState: string;
  send: (data: string) => void;
  close: () => void;
  onopen: (() => void) | null;
  onmessage: ((event: { data: unknown }) => void) | null;
}

export interface TrackEventLike {
  track?: AudioTrackLike | null;
  streams?: unknown[];
}

export interface PeerConnectionLike {
  iceGatheringState: string;
  connectionState?: string;
  localDescription: { sdp?: string; type?: string } | null;
  addTrack: (track: AudioTrackLike, stream: MediaStreamLike) => unknown;
  createDataChannel: (label: string) => DataChannelLike;
  createOffer: () => Promise<{ sdp?: string; type?: string }>;
  setLocalDescription: (description: { type?: string; sdp?: string }) => Promise<void>;
  setRemoteDescription: (description: { type: 'answer'; sdp: string }) => Promise<void>;
  close: () => void;
  addEventListener?: (type: string, listener: () => void) => void;
  removeEventListener?: (type: string, listener: () => void) => void;
  ontrack?: ((event: TrackEventLike) => void) | null;
  onconnectionstatechange?: (() => void) | null;
}

export interface VoiceDeps {
  getUserMedia: (constraints: MediaStreamConstraints) => Promise<MediaStreamLike>;
  createPeerConnection: (configuration: RTCConfiguration) => PeerConnectionLike;
  setTimeout?: (handler: () => void, timeout: number) => unknown;
}

/**
 * Codex speaks the OpenAI realtime event protocol over this channel. The
 * offer must include it, otherwise the session negotiates media only and
 * neither transcripts nor turn events ever reach the client.
 */
export const REALTIME_EVENTS_CHANNEL = 'oai-events';

export type CallConnectionState = 'connecting' | 'connected' | 'failed' | 'closed';

export interface DialOptions {
  iceGatheringTimeoutMs?: number;
  /** Receives the remote audio track once media starts flowing. */
  onRemoteTrack?: (track: AudioTrackLike, streams: unknown[]) => void;
  /** Raw realtime events from the data channel, already JSON-decoded. */
  onRealtimeEvent?: (event: Record<string, unknown>) => void;
  onConnectionState?: (state: CallConnectionState) => void;
  onEventsChannelOpen?: () => void;
}

export interface VoiceDial {
  offerSdp: string;
  stream: MediaStreamLike;
  applyAnswer: (answerSdp: string) => Promise<void>;
  setMuted: (muted: boolean) => void;
  /** Send a realtime client event; returns false when the channel is not open. */
  sendEvent: (event: Record<string, unknown>) => boolean;
  /** Live state of the realtime events channel, for diagnostics in the UI. */
  eventsChannelState: () => string;
  close: () => void;
}

/** Constraints tuned for a phone call: kill echo and room noise first. */
export const CALL_AUDIO_CONSTRAINTS: MediaStreamConstraints = {
  video: false,
  audio: {
    echoCancellation: true,
    noiseSuppression: true,
    autoGainControl: true,
    channelCount: 1,
  },
};

export function waitForIceGathering(
  connection: PeerConnectionLike,
  timeoutMs: number,
  deps: Pick<VoiceDeps, 'setTimeout'> = {},
): Promise<void> {
  if (connection.iceGatheringState === 'complete') return Promise.resolve();

  return new Promise((resolve) => {
    let settled = false;
    const finish = () => {
      if (settled) return;
      settled = true;
      connection.removeEventListener?.('icegatheringstatechange', check);
      resolve();
    };
    const check = () => {
      if (connection.iceGatheringState === 'complete') finish();
    };
    connection.addEventListener?.('icegatheringstatechange', check);
    const schedule = deps.setTimeout ?? ((handler, timeout) => setTimeout(handler, timeout));
    schedule(finish, timeoutMs);
  });
}

export function parseRealtimeEvent(raw: unknown): Record<string, unknown> | null {
  if (typeof raw !== 'string') return null;
  try {
    const parsed = JSON.parse(raw) as unknown;
    return parsed && typeof parsed === 'object' && !Array.isArray(parsed)
      ? (parsed as Record<string, unknown>)
      : null;
  } catch {
    return null;
  }
}

function mapConnectionState(state: string | undefined): CallConnectionState | null {
  switch (state) {
    case 'connected':
      return 'connected';
    case 'failed':
    case 'disconnected':
      return 'failed';
    case 'closed':
      return 'closed';
    case 'new':
    case 'connecting':
      return 'connecting';
    default:
      return null;
  }
}

export async function dialVoiceCall(
  deps: VoiceDeps,
  options: DialOptions = {},
): Promise<VoiceDial> {
  const stream = await deps.getUserMedia(CALL_AUDIO_CONSTRAINTS);
  const connection = deps.createPeerConnection({ iceServers: [] });

  connection.ontrack = (event) => {
    if (event.track) options.onRemoteTrack?.(event.track, event.streams ?? []);
  };
  connection.onconnectionstatechange = () => {
    const mapped = mapConnectionState(connection.connectionState);
    if (mapped) options.onConnectionState?.(mapped);
  };

  for (const track of stream.getAudioTracks()) {
    connection.addTrack(track, stream);
  }

  // Must exist before createOffer so it is part of the negotiated SDP.
  const events = connection.createDataChannel(REALTIME_EVENTS_CHANNEL);
  events.onopen = () => options.onEventsChannelOpen?.();
  events.onmessage = (message) => {
    const parsed = parseRealtimeEvent(message.data);
    if (parsed) options.onRealtimeEvent?.(parsed);
  };

  const offer = await connection.createOffer();
  await connection.setLocalDescription(offer);
  await waitForIceGathering(connection, options.iceGatheringTimeoutMs ?? 3000, deps);

  const offerSdp = connection.localDescription?.sdp ?? offer.sdp ?? '';
  if (!offerSdp.trim()) {
    for (const track of stream.getAudioTracks()) track.stop();
    connection.close();
    throw new Error('The browser produced an empty call offer.');
  }

  return {
    offerSdp,
    stream,
    applyAnswer: async (answerSdp: string) => {
      await connection.setRemoteDescription({ type: 'answer', sdp: answerSdp });
    },
    setMuted: (muted: boolean) => {
      for (const track of stream.getAudioTracks()) {
        track.enabled = !muted;
      }
    },
    sendEvent: (event) => {
      if (events.readyState !== 'open') return false;
      try {
        events.send(JSON.stringify(event));
        return true;
      } catch {
        return false;
      }
    },
    eventsChannelState: () => events.readyState,
    close: () => {
      try {
        events.close();
      } catch {
        // already closed
      }
      for (const track of stream.getAudioTracks()) {
        track.stop();
      }
      connection.close();
    },
  };
}
