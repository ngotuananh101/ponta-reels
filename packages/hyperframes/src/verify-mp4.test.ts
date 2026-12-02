import { expect, test } from 'vitest';
import { verifyMp4Probe } from './verify-mp4.js';

const format = { format_name: 'mov,mp4,m4a,3gp,3g2,mj2', duration: '5.000000' };
const video = {
  codec_type: 'video', codec_name: 'h264', width: 1280, height: 720,
  avg_frame_rate: '30/1', duration: '5.000000',
};
const audio = { codec_type: 'audio', codec_name: 'aac', duration: '5.000000' };
const valid = { format, streams: [video, audio] };

test('accepts a five-second H.264 MP4 with AAC audio', () => {
  expect(() => verifyMp4Probe(valid)).not.toThrow();
});

test.each([
  ['missing AAC audio', { format, streams: [video] }, /AAC/],
  ['incorrect dimensions', { format, streams: [{ ...video, width: 1920, height: 1080 }, audio] }, /1280.720/],
  ['incorrect frame rate', { format, streams: [{ ...video, avg_frame_rate: '25/1' }, audio] }, /30 fps/],
  ['incorrect duration', { ...valid, format: { ...format, duration: '5.04' } }, /duration/],
  ['truncated audio', { format, streams: [video, { ...audio, duration: '2' }] }, /duration/],
  ['invalid probe data', { format, streams: null }, /probe/],
  ['wrong container', { ...valid, format: { ...format, format_name: 'matroska,webm' } }, /container/],
] as const)('rejects %s', (_label, probe, message) => {
  expect(() => verifyMp4Probe(probe)).toThrow(message);
});
