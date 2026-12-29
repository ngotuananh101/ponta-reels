const player = document.querySelector('hyperframes-player');
const status = document.querySelector('#status');
const seek = document.querySelector('#seek');
const clock = document.querySelector('#clock');
const play = document.querySelector('#play');
const pause = document.querySelector('#pause');
function stamp(time) {
  const seconds = Math.floor(time);
  return Math.floor(seconds / 60) + ':' + String(seconds % 60).padStart(2, '0');
}
function updateTime() {
  const duration = Number.isFinite(player.duration) ? Math.max(0, player.duration) : 0;
  const time = Math.min(duration, Math.max(0, player.currentTime || 0));
  seek.max = String(duration);
  seek.value = String(time);
  clock.textContent = stamp(time) + ' / ' + stamp(duration);
  seek.setAttribute('aria-valuetext', clock.textContent);
}
function setReady(ready) {
  seek.disabled = play.disabled = pause.disabled = !ready;
  if (ready) updateTime();
}
player.addEventListener('ready', () => {
  setReady(true);
  status.hidden = true;
});
player.addEventListener('error', () => {
  setReady(false);
  status.textContent = 'Không thể xem trước / Preview unavailable';
  status.hidden = false;
});
for (const event of ['timeupdate', 'durationchange', 'ended', 'pause']) player.addEventListener(event, updateTime);
seek.addEventListener('input', () => {
  player.seek(seek.valueAsNumber, { keepPlaying: true });
  updateTime();
});
play.addEventListener('click', () => player.play());
pause.addEventListener('click', () => player.pause());
