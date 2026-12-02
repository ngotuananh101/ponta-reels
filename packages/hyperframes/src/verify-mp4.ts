function record(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value);
}

function checkDuration(duration: unknown, label: string): void {
  const seconds = typeof duration === 'string' && duration.trim() !== '' ? Number(duration) : NaN;
  if (!Number.isFinite(seconds) || Math.abs(seconds - 5) > 1 / 30) {
    throw new Error(`${label} duration must be within one frame of 5 seconds`);
  }
}

export function verifyMp4Probe(probe: unknown): void {
  if (!record(probe) || !record(probe.format) || !Array.isArray(probe.streams)) {
    throw new Error('Invalid ffprobe result');
  }
  const { format_name, duration } = probe.format;
  if (typeof format_name !== 'string' || !format_name.split(',').includes('mp4')) {
    throw new Error('Expected an MP4 container');
  }
  const streams = (probe.streams as unknown[]).filter(record);
  const video = streams.find((stream) => stream.codec_type === 'video');
  const audio = streams.find((stream) => stream.codec_type === 'audio');
  if (!video || video.codec_name !== 'h264') throw new Error('Expected an H.264 video stream');
  if (!audio || audio.codec_name !== 'aac') throw new Error('Expected an AAC audio stream');
  if (video.width !== 1280 || video.height !== 720) throw new Error('Expected 1280×720 video');
  const rate = typeof video.avg_frame_rate === 'string' ? /^(\d+)\/(\d+)$/.exec(video.avg_frame_rate) : null;
  if (!rate || Number(rate[1]) / Number(rate[2]) !== 30) throw new Error('Expected 30 fps video');
  checkDuration(duration, 'Container');
  checkDuration(video.duration, 'Video stream');
  checkDuration(audio.duration, 'Audio stream');
}
