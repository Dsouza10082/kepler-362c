class XtendedSound {
  constructor(atlas, onError = console.warn) {
    this.onError = onError;
    this.clips = new Map(Object.entries(atlas.animations).map(([id, state]) => {
      const clip = new Audio(state.sound);
      clip.preload = 'auto';
      clip.loop = false;
      return [id, clip];
    }));
    this.active = null;
    this.volume = 0.65;
    this.enabled = true;
    this.token = 0;
  }
  configure(enabled, volume) {
    this.enabled = enabled;
    this.volume = Math.max(0, Math.min(1, volume));
    if (!enabled || !this.volume) this.stop();
    else if (this.active) this.active.volume = this.volume;
  }
  stop() {
    this.token++;
    if (this.active) this.active.pause();
    this.active = null;
  }
  async play(id) {
    const clip = this.clips.get(id);
    if (!clip) return;
    this.stop();
    if (!this.enabled || !this.volume) return;
    const token = this.token;
    this.active = clip;
    try {
      clip.volume = this.volume;
      clip.currentTime = 0;
      await clip.play();
    } catch (e) {
      if (token === this.token) this.onError(e);
    }
  }
}
window.XtendedSound = XtendedSound;
