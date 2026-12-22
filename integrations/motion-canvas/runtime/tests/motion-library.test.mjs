import assert from 'node:assert/strict';
import fs from 'node:fs';
import test from 'node:test';
import {stripTypeScriptTypes} from 'node:module';
// The library ships as TypeScript that only the renderer's bundler compiles. Erasing its
// types is enough to run the exact first-party arithmetic without a browser.
const url=new URL('../../../composition/motion/semwright-motion-library.ts',import.meta.url);
const signal="const BBox=null;const createSignal=initial=>{let value=initial;return (...next)=>next.length?void(value=next[0]):value;};";
const source=fs.readFileSync(url,'utf8');
const imported="import {BBox,createSignal} from '@motion-canvas/core';";
assert.ok(source.includes(imported));
const script=stripTypeScriptTypes(source.replace(imported,signal))+'\nexport {kernels,insideDistance};';
const {cubicBezier,spring,customCurve,installPixelEffects,pixelEffectParameter,kernels,insideDistance}=
 await import('data:text/javascript;base64,'+Buffer.from(script).toString('base64'));
const near=(actual,expected,tolerance,label)=>assert.ok(Math.abs(actual-expected)<=tolerance,`${label}: ${actual} != ${expected}`);

test('every custom curve starts and ends exactly on the authored values',()=>{
 const curves=[cubicBezier(0,0,1,1),cubicBezier(.34,1.56,.64,1),cubicBezier(1,-2,0,3)];
 for(let bounce=0;bounce<=.9;bounce+=.05)curves.push(spring(bounce));
 for(const curve of curves){
  assert.equal(curve(0),0);assert.equal(curve(1),1);
  assert.equal(curve(0,-40,260),-40);assert.equal(curve(1,-40,260),260);
  assert.equal(curve(-.1),0);assert.equal(curve(1.1),1);
 }
});
test('cubic bezier matches the parametric definition',()=>{
 for(const [x1,y1,x2,y2] of [[.25,.1,.25,1],[.42,0,.58,1],[.34,1.56,.64,1],[1,0,0,1],[0,1,1,0]]){
  const curve=cubicBezier(x1,y1,x2,y2),at=(a,b,t)=>3*(1-t)**2*t*a+3*(1-t)*t*t*b+t**3;
  for(let t=.05;t<1;t+=.05){
   // Vertical tangents magnify the error in x, so compare the point instead of y alone.
   const x=at(x1,x2,t),low=curve(Math.max(0,x-1e-9)),high=curve(Math.min(1,x+1e-9)),y=at(y1,y2,t);
   assert.ok(y>=Math.min(low,high)-1e-4&&y<=Math.max(low,high)+1e-4,`${[x1,y1,x2,y2]} at ${t}`);
  }
 }
 const linear=cubicBezier(1/3,1/3,2/3,2/3);
 for(let t=0;t<=1;t+=.1)near(linear(t),t,1e-9,'linear');
});
test('spring follows the damped oscillator equation',()=>{
 for(const bounce of [0,.2,.5,.9]){
  // omega follows from the documented decay; integrate x'' = w^2(1-x) - 2zwx' directly.
  const damping=1-bounce,omega=9.233413476451586/damping,curve=spring(bounce),steps=200000,h=1/steps;
  let x=0,v=0,peak=0;
  for(let i=1;i<=steps;i++){
   const a=(p,q)=>omega*omega*(1-p)-2*damping*omega*q;
   const mx=x+v*h/2,mv=v+a(x,v)*h/2;x+=mv*h;v+=a(mx,mv)*h;peak=Math.max(peak,x);
   if(i%20000===0&&i<steps)near(curve(i/steps),x,1.1e-3,`bounce ${bounce} at ${i/steps}`);
  }
  near(x,1,1.001e-3,`bounce ${bounce} settles`);
  assert.equal(peak>1.0005,bounce>0,`bounce ${bounce} overshoot`);
 }
});
test('curves reject anything outside the closed contract',()=>{
 for(const invalid of [()=>cubicBezier(-.1,0,1,1),()=>cubicBezier(0,0,1.1,1),()=>cubicBezier(0,-2.1,1,1),()=>cubicBezier(0,0,1,NaN),
  ()=>spring(-.1),()=>spring(.91),()=>spring('0.5'),()=>customCurve({script:'x'})])assert.throws(invalid);
 assert.equal(customCurve({spring:{bounce:.3}})(.4),spring(.3)(.4));
});

const pixels=(width,height,paint)=>{
 const data=new Uint8ClampedArray(width*height*4);
 for(let y=0;y<height;y++)for(let x=0;x<width;x++)data.set(paint(x,y),(y*width+x)*4);
 return {width,height,data};
};
const at=(image,x,y)=>[...image.data.subarray((y*image.width+x)*4,(y*image.width+x)*4+4)];
const white=[255,255,255,255],clear=[0,0,0,0];
const run=(kind,source,values,extra={})=>kernels[kind]({source,scale:1,origin:{x:0,y:0},backdrop:()=>assert.fail('unexpected backdrop'),...extra},values);

test('neutral parameters leave the pixels untouched',()=>{
 const source=pixels(16,16,(x,y)=>[x*16,y*16,90,255]);
 for(const [kind,values] of [['rgb_split',{offset:0,angle:30}],['pixelate',{cell:1}],['wave',{amplitude:0,wavelength:40,phase:.3,angle:0}],['block_dissolve',{cell:4,progress:0,seed:1}]])
  assert.deepEqual(run(kind,source,values).data,source.data,kind);
});
test('rgb split moves red forward and blue back',()=>{
 const out=run('rgb_split',pixels(32,3,x=>x===16?white:clear),{offset:4,angle:0});
 assert.deepEqual(at(out,20,1),[255,0,0,255]);assert.deepEqual(at(out,16,1),[0,255,0,255]);assert.deepEqual(at(out,12,1),[0,0,255,255]);
 assert.deepEqual(at(out,18,1),clear);
});
test('pixelate averages colour and coverage on a grid anchored at the node',()=>{
 const out=run('pixelate',pixels(8,8,x=>x<2?[200,100,0,255]:clear),{cell:4});
 assert.deepEqual(at(out,0,0),at(out,3,3));assert.deepEqual(at(out,0,0),[200,100,0,128]);assert.deepEqual(at(out,4,0),clear);
 const shifted=run('pixelate',pixels(8,8,x=>x<2?[200,100,0,255]:clear),{cell:4},{origin:{x:2,y:0}});
 assert.deepEqual(at(shifted,1,0),[200,100,0,255]);assert.deepEqual(at(shifted,2,0),clear);
});
test('wave displaces across its direction of travel',()=>{
 const line=pixels(40,40,(x,y)=>y===20?white:clear),out=run('wave',line,{amplitude:6,wavelength:40,phase:0,angle:0});
 assert.deepEqual(at(out,0,20),white);assert.deepEqual(at(out,10,20),clear);
 const rows=[10,30].map(x=>Array.from({length:40},(_,y)=>y).find(y=>at(out,x,y)[3]>200));
 assert.deepEqual(rows.map(y=>Math.abs(y-20)),[6,6]);assert.notEqual(rows[0],rows[1]);
});
test('block dissolve is repeatable, monotonic and complete',()=>{
 const source=pixels(64,64,()=>white),values=progress=>({cell:8,progress,seed:7});
 const kept=progress=>{const out=run('block_dissolve',source,values(progress));return Array.from({length:4096},(_,i)=>out.data[i*4+3]>0);};
 const early=kept(.3),late=kept(.7);
 assert.deepEqual(early,kept(.3));assert.ok(late.every((visible,i)=>!visible||early[i]));
 near(early.filter(Boolean).length/4096,.7,.2,'progress');
 assert.ok(kept(1).every(visible=>!visible));
 assert.notDeepEqual(run('block_dissolve',source,{cell:8,progress:.5,seed:8}).data,run('block_dissolve',source,values(.5)).data);
});
test('distance to the edge is exact',()=>{
 const shape=pixels(21,17,(x,y)=>x>=3&&x<18&&y>=4&&y<13?white:clear),distance=insideDistance(shape);
 for(let y=0;y<17;y++)for(let x=0;x<21;x++){
  let best=at(shape,x,y)[3]?Infinity:0;
  for(let v=0;v<17;v++)for(let u=0;u<21;u++)if(!at(shape,u,v)[3])best=Math.min(best,Math.hypot(u-x,v-y));
  near(distance[y*21+x],best,1e-5,`${x},${y}`);
 }
});
test('liquid glass keeps the middle clear, bends the rim and stays inside its silhouette',()=>{
 const source=pixels(80,80,(x,y)=>Math.hypot(x-39.5,y-39.5)<36?white:clear);
 const backdrop=margin=>({pixels:pixels(80+2*margin,80+2*margin,x=>[x-margin+80,0,0,255]),x:-margin,y:-margin});
 const out=run('liquid_glass',source,{refraction:20,bezel:16,dispersion:0,frost:0,tint:0,highlight:0},{backdrop});
 assert.deepEqual(at(out,40,40),[120,0,0,255]);assert.deepEqual(at(out,1,1),clear);
 const bend=x=>at(out,x,40)[0]-(x+80);
 assert.ok(bend(6)>4,`left rim ${bend(6)}`);near(bend(73),-bend(6),2,'symmetry');
 const empty=()=>({pixels:pixels(1,1,()=>clear),x:0,y:0});
 assert.deepEqual(at(run('liquid_glass',source,{refraction:20,bezel:16,dispersion:0,frost:0,tint:0,highlight:0},{backdrop:empty}),40,40),clear);
 // White glass over nothing is translucent white, never grey.
 assert.deepEqual(at(run('liquid_glass',source,{refraction:20,bezel:16,dispersion:0,frost:0,tint:.2,highlight:0},{backdrop:empty}),40,40),[255,255,255,51]);
});

const node=()=>{let padding={addScalar:n=>n};return {drawn:[],cachePadding(next){if(!next)return padding;this.padding=next;},requiresCache:()=>false,worldSpaceCacheBBox:()=>null,renderFromSource(...args){this.drawn.push(args);}};};
test('installation is closed, bounded and once per node',()=>{
 const target=node();
 installPixelEffects(target,[{id:'split',kind:'rgb_split',parameters:{offset:9}},{id:'cells',kind:'pixelate'}]);
 assert.equal(target.requiresCache(),true);assert.equal(target.padding(),9+1+16);
 const offset=pixelEffectParameter(target,'split','offset');
 assert.equal(offset.get(),9);offset.set(1e6);assert.equal(offset.get(),256);offset.set(-5);assert.equal(offset.get(),0);
 assert.throws(()=>installPixelEffects(target,[{id:'again',kind:'pixelate'}]));
 assert.throws(()=>pixelEffectParameter(target,'cells','offset'));assert.throws(()=>pixelEffectParameter(target,'other','cell'));
 for(const invalid of [[],Array.from({length:5},(_,i)=>({id:`e${i}`,kind:'pixelate'})),[{id:'a',kind:'shader'}],[{id:'a',kind:'constructor'}],
  [{id:'a',kind:'pixelate'},{id:'a',kind:'wave'}],[{id:'a',kind:'pixelate',parameters:{glsl:1}}],[{id:'a',kind:'pixelate',parameters:{cell:0}}],[{id:'a',kind:'pixelate',parameters:{cell:'4'}}]])
  assert.throws(()=>installPixelEffects(node(),invalid));
});
test('the library carries no code, network or GPU surface',()=>{
 assert.doesNotMatch(source.replace(/\/\*\*[\s\S]*?\*\/|\/\/.*$/gm,''),/\b(eval|Function|fetch|XMLHttpRequest|WebSocket|webgl2?|experimental-webgl|Date|random|import\s*\()\b/);
});
