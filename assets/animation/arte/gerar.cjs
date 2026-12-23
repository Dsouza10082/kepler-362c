const { createCanvas } = require('@napi-rs/canvas');
const sharp = require('sharp');
const draw = require('./desenho.cjs');
const atlas = require('../ui/xtended-agent.json');
const { frameWidth, frameHeight, columns, rows, width, height } = atlas;
async function gerar() {
  const partes = [];
  for (let row = 0; row < rows; row++) {
    for (let i = 0; i < columns; i++) {
      const c = createCanvas(frameWidth * 3, frameHeight * 3);
      draw(c, row, i);
      const {data, info} = await sharp(c.toBuffer('image/png')).resize(frameWidth, frameHeight).ensureAlpha().raw().toBuffer({resolveWithObject:true});
      const input = await sharp(data,{raw:info}).png().toBuffer();
      partes.push({input, top: row * frameHeight, left: i * frameWidth});
    }
  }
  await sharp({create: {width, height, channels:4, background:'#00000000'}})
    .composite(partes).png({compressionLevel:9}).toFile('xtended-novo.png');
}
gerar().catch(e => { console.error(e); process.exitCode = 1; });
