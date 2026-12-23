// Cada instância compartilha uma única imagem entre seus canvases.
class XtendedSprite {
  constructor(atlas, canvases) {
    this.atlas = atlas;
    this.targets = canvases.map(el => el.getContext('2d'));
    this.image = new Image();
    this.image.onload = () => this.play(this.id, this.reduced);
    this.image.onerror = () => console.error("Falha ao carregar", atlas.image);
    this.id = 'repouso';
    this.reduced = false;
    this.image.src = atlas.image;
  }

  play(id, reduced = false) {
    if (!Object.prototype.hasOwnProperty.call(this.atlas.animations, id)) return false;
    this.stop();
    this.id = id;
    this.reduced = reduced;
    if (!this.image.naturalWidth) return true;
    const { frameWidth: w, frameHeight: h } = this.atlas;
    const { row, frames, frameMs, loop, poster } = this.atlas.animations[id];
    const start = performance.now();
    const tick = () => {
      const elapsed = performance.now() - start;
      const frame = Math.floor(elapsed / frameMs);
      const col = reduced ? poster : loop ? frame % frames : Math.min(frame, frames - 1);
      for (const ctx of this.targets) {
        const { width, height } = ctx.canvas;
        ctx.clearRect(0, 0, width, height);
        ctx.drawImage(this.image, col * w, row * h, w, h, 0, 0, width, height);
      }
      if (!reduced && (loop || col < frames - 1)) {
        const next = (frame + 1) * frameMs;
        this.timer = setTimeout(tick, Math.max(1, Math.ceil(next - (performance.now() - start))));
      }
    };
    tick();
    return true;
  }

  stop() { clearTimeout(this.timer); }
}
window.XtendedSprite = XtendedSprite;
