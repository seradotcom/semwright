import {Scene2D} from '@motion-canvas/2d';
import {Logger, PlaybackManager, PlaybackState, PlaybackStatus, SharedWebGLContext, Vector2} from '@motion-canvas/core';
import {ReadOnlyTimeEvents} from '@motion-canvas/core/lib/scenes/timeEvents/ReadOnlyTimeEvents';
import {createAuthoringScene, type NativeSceneData} from '../../../composition/motion/native';

type ShotCase = {fpsNum: number; fpsDen: number; cutFrame: number; endFrame: number};

// Geometry and the [0, 1), [1, 4) intervals come from a synthetic
// Motionwright Film projected from two saved scenes. Use stable local IDs.
function makeFilm({fpsNum, fpsDen, cutFrame, endFrame}: ShotCase): NativeSceneData {
  const at = (frame: number) => ({num: String(2 * frame * fpsDen), den: String(2 * fpsNum)});
  const font = {family: 'sans-serif', asset_digest: null, fallback: 'sans-serif', permitted_fallbacks: []};
  const shot = (id: string, fill: string, start: number, end: number): NativeSceneData['shots'][number] => ({
    id, archetype: 'statement', start: at(start), end: at(end),
    layers: [{id: 'layer-p1', order: 1, intentional_overlay: false}],
    annotations: [], captions: [],
    subjects: [{
      id: 'node-' + id, role: 'rectangle', parent: null, layer: 'layer-p1',
      content: {kind: 'rectangle', fill, radius: 0, stroke: '#5A6570'},
      layout: {kind: 'fixed', position: {x: 0, y: 0}, size: {width: 240, height: 180}},
      initially_visible: true, clip_intentional: false,
    }],
  });
  return {
    version: 1, id: 'mw-run-0', start: at(0), end: at(endFrame),
    width: 1920, height: 1080, aspect: 'landscape',
    safe_area: {top: 54, right: 96, bottom: 54, left: 96},
    editorial: {font, mono_font: font, type_scale: {}, colors: {text: '#ffffff'}, spacing: {},
      stroke: 0, corner_radius: 0},
    shots: [shot('opening', '#f02020', 0, cutFrame), shot('proof', '#20f020', cutFrame, endFrame)],
    instructions: [], cues: {},
  };
}

async function observeShotCut(options: ShotCase) {
  const data = makeFilm(options);
  const logger = new Logger();
  const playback = new PlaybackManager();
  playback.fps = options.fpsNum / options.fpsDen;
  playback.state = PlaybackState.Rendering;
  const scene = new Scene2D({
    ...createAuthoringScene(data, {}), name: data.id, logger,
    playback: new PlaybackStatus(playback), size: new Vector2(data.width, data.height),
    resolutionScale: 1, timeEventsClass: ReadOnlyTimeEvents,
    sharedWebGLContext: new SharedWebGLContext(logger), experimentalFeatures: false,
  });
  const canvas = document.createElement('canvas');
  canvas.width = data.width;
  canvas.height = data.height;
  const context = canvas.getContext('2d', {willReadFrequently: true});
  if (!context) throw new Error('Canvas2D context is unavailable');

  try {
    await scene.recalculate(frame => { playback.frame = frame; });
    const lastFixedFrame = scene.lastFrame - scene.firstFrame;
    playback.frame = 0;
    await scene.reset();
    const pixels: number[][] = [];
    for (let frame = 0; frame < options.endFrame; frame++) {
      if (frame > 0) {
        playback.frame++;
        await scene.next();
      }
      context.clearRect(0, 0, data.width, data.height);
      await scene.render(context);
      pixels.push([...context.getImageData(data.width / 2, data.height / 2, 1, 1).data]);
    }
    return {lastFixedFrame, pixels};
  } finally {
    scene.execute(() => scene.getView().dispose());
  }
}

Object.assign(window, {observeShotCut});
