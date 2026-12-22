/** First-party timing curves and pixel effects shared by both Motion Canvas compilers.
 * Callers pass validated numbers and closed names only: there is no shader source,
 * callback, eval, URL or font input. Effects run as plain arithmetic on 2D canvas
 * pixels, so they need neither WebGL nor a GPU inside the render sandbox.
 */
import type {Node} from '@motion-canvas/2d';
import {BBox,createSignal} from '@motion-canvas/core';
import type {TimingFunction} from '@motion-canvas/core';

function check(value:unknown,message:string):asserts value{if(!value)throw new Error(message);}
function bounded(value:unknown,min:number,max:number,name:string):number{
 check(typeof value==='number'&&Number.isFinite(value)&&value>=min&&value<=max,`invalid ${name}`);
 return value;
}

export type CubicBezierCurve={x1:number;y1:number;x2:number;y2:number};
export type SpringCurve={bounce:number};
export type CustomCurve={cubic_bezier:CubicBezierCurve}|{spring:SpringCurve};

/** CSS cubic-bezier semantics: x is time and stays monotonic, y may overshoot. */
export function cubicBezier(x1:number,y1:number,x2:number,y2:number):TimingFunction{
 bounded(x1,0,1,'curve x1');bounded(x2,0,1,'curve x2');
 bounded(y1,-2,3,'curve y1');bounded(y2,-2,3,'curve y2');
 const at=(a:number,b:number,t:number)=>((1-3*b+3*a)*t+(3*b-6*a))*t*t+3*a*t;
 return (value,from=0,to=1)=>{
  let progress:number;
  if(value<=0)progress=0;
  else if(value>=1)progress=1;
  else{
   // x(t) is monotonic on [0,1], so bisection always converges and uses only
   // basic arithmetic. 40 halvings resolve far below one output pixel.
   let low=0,high=1;
   for(let i=0;i<40;i++){const middle=(low+high)/2;if(at(x1,x2,middle)<value)low=middle;else high=middle;}
   progress=at(y1,y2,(low+high)/2);
  }
  return from+(to-from)*progress;
 };
}

/** Decay rate at which every admitted spring is within 0.1% of rest at the end. */
const SPRING_DECAY=9.233413476451586;
/** Closed-form damped oscillator released from rest. The authored duration is its
 * settling time, so the frame count never depends on the spring. */
export function spring(bounce:number):TimingFunction{
 bounded(bounce,0,0.9,'spring bounce');
 const damping=1-bounce;
 const swing=SPRING_DECAY*Math.sqrt(1-damping*damping)/damping;
 const position=(t:number)=>{
  const decay=Math.exp(-SPRING_DECAY*t);
  return swing<1e-6?1-decay*(1+SPRING_DECAY*t)
   :1-decay*(Math.cos(swing*t)+SPRING_DECAY/swing*Math.sin(swing*t));
 };
 const residual=1-position(1);
 return (value,from=0,to=1)=>{
  // Distribute the sub-0.1% residual so that the last frame lands exactly.
  const progress=value<=0?0:value>=1?1:position(value)+residual*value;
  return from+(to-from)*progress;
 };
}

export function customCurve(curve:CustomCurve):TimingFunction{
 if('cubic_bezier' in curve){const c=curve.cubic_bezier;return cubicBezier(c.x1,c.y1,c.x2,c.y2);}
 check('spring' in curve,'unknown custom curve');
 return spring(curve.spring.bounce);
}

// Bounds and defaults as [minimum, maximum, default]. The Rust contract owns this
// table; a test compares both copies.
// BEGIN PIXEL EFFECT TABLE
const EFFECTS={
 "liquid_glass":{"refraction":[0,256,32],"bezel":[1,512,40],"dispersion":[0,1,0.15],"frost":[0,64,4],"tint":[0,1,0.12],"highlight":[0,1,0.35]},
 "rgb_split":{"offset":[0,256,12],"angle":[-3600,3600,0]},
 "pixelate":{"cell":[1,512,16]},
 "wave":{"amplitude":[0,256,12],"wavelength":[4,8192,160],"phase":[-1000,1000,0],"angle":[-3600,3600,0]},
 "block_dissolve":{"cell":[1,512,24],"progress":[0,1,0],"seed":[0,65535,1]}
} as const;
// END PIXEL EFFECT TABLE
export type PixelEffectKind=keyof typeof EFFECTS;
export type PixelEffect={id:string;kind:PixelEffectKind;parameters?:Readonly<Record<string,number>>};
type Bounds=readonly [number,number,number];
type Values=Record<string,number>;
type Installed={kind:PixelEffectKind;bounds:Readonly<Record<string,Bounds>>;values:Record<string,()=>number>;set:(name:string,value:number)=>void};
const installations=new WeakMap<Node,Map<string,Installed>>();

/** Straight-alpha RGBA8 pixels, exactly as the 2D canvas reports them. */
type Pixels={width:number;height:number;data:Uint8ClampedArray};
type Frame={
 source:Pixels;
 /** Canvas pixels per authored pixel at this node. */
 scale:number;
 /** The node origin inside the source buffer. */
 origin:{x:number;y:number};
 /** Reads what is already painted behind the source, plus a margin around it. */
 backdrop:(margin:number)=>{pixels:Pixels;x:number;y:number};
};
const blank=(like:Pixels):Pixels=>({width:like.width,height:like.height,data:new Uint8ClampedArray(like.data.length)});
/** Bilinear sample with premultiplied weights into out as [r,g,b,a], 0..255. */
function sample(from:Pixels,x:number,y:number,clampEdges:boolean,out:Float64Array){
 if(clampEdges){x=Math.min(Math.max(x,0),from.width-1);y=Math.min(Math.max(y,0),from.height-1);}
 const left=Math.floor(x),top=Math.floor(y),fx=x-left,fy=y-top;
 out[0]=out[1]=out[2]=out[3]=0;
 for(let corner=0;corner<4;corner++){
  const cx=left+(corner&1),cy=top+(corner>>1);
  const weight=((corner&1)?fx:1-fx)*((corner>>1)?fy:1-fy);
  if(weight===0||cx<0||cy<0||cx>=from.width||cy>=from.height)continue;
  const at=(cy*from.width+cx)*4,alpha=from.data[at+3]*weight;
  out[0]+=from.data[at]*alpha;out[1]+=from.data[at+1]*alpha;out[2]+=from.data[at+2]*alpha;out[3]+=alpha;
 }
 if(out[3]>0){out[0]/=out[3];out[1]/=out[3];out[2]/=out[3];}
}
function direction(degrees:number){const a=degrees*Math.PI/180;return {x:Math.cos(a),y:Math.sin(a)};}

function rgbSplit({source,scale}:Frame,v:Values):Pixels{
 const reach=v.offset*scale;if(reach===0)return source;
 const d=direction(v.angle),out=blank(source),red=new Float64Array(4),mid=new Float64Array(4),blue=new Float64Array(4);
 for(let y=0,at=0;y<source.height;y++)for(let x=0;x<source.width;x++,at+=4){
  sample(source,x-d.x*reach,y-d.y*reach,false,red);
  sample(source,x,y,false,mid);
  sample(source,x+d.x*reach,y+d.y*reach,false,blue);
  const alpha=Math.max(red[3],mid[3],blue[3]);if(alpha===0)continue;
  out.data[at]=red[0]*red[3]/alpha;out.data[at+1]=mid[1]*mid[3]/alpha;out.data[at+2]=blue[2]*blue[3]/alpha;out.data[at+3]=alpha;
 }
 return out;
}
function pixelate({source,scale,origin}:Frame,v:Values):Pixels{
 const cell=Math.max(1,v.cell*scale);if(cell<=1)return source;
 const column=(x:number)=>Math.floor((x+0.5-origin.x)/cell),row=(y:number)=>Math.floor((y+0.5-origin.y)/cell);
 const firstColumn=column(0),firstRow=row(0),columns=column(source.width-1)-firstColumn+1,rows=row(source.height-1)-firstRow+1;
 const sums=new Float64Array(columns*rows*5),out=blank(source);
 const slot=(x:number,y:number)=>((row(y)-firstRow)*columns+column(x)-firstColumn)*5;
 for(let y=0,at=0;y<source.height;y++)for(let x=0;x<source.width;x++,at+=4){
  const s=slot(x,y),alpha=source.data[at+3];
  sums[s]+=source.data[at]*alpha;sums[s+1]+=source.data[at+1]*alpha;sums[s+2]+=source.data[at+2]*alpha;sums[s+3]+=alpha;sums[s+4]++;
 }
 for(let y=0,at=0;y<source.height;y++)for(let x=0;x<source.width;x++,at+=4){
  const s=slot(x,y),alpha=sums[s+3];if(alpha===0)continue;
  out.data[at]=sums[s]/alpha;out.data[at+1]=sums[s+1]/alpha;out.data[at+2]=sums[s+2]/alpha;out.data[at+3]=alpha/sums[s+4];
 }
 return out;
}
function wave({source,scale,origin}:Frame,v:Values):Pixels{
 const reach=v.amplitude*scale;if(reach===0)return source;
 // The wave travels along angle and displaces pixels across it.
 const d=direction(v.angle),length=v.wavelength*scale,out=blank(source),pixel=new Float64Array(4);
 for(let y=0,at=0;y<source.height;y++)for(let x=0;x<source.width;x++,at+=4){
  const along=(x-origin.x)*d.x+(y-origin.y)*d.y;
  const shift=reach*Math.sin((along/length-v.phase)*2*Math.PI);
  sample(source,x+d.y*shift,y-d.x*shift,false,pixel);
  out.data[at]=pixel[0];out.data[at+1]=pixel[1];out.data[at+2]=pixel[2];out.data[at+3]=pixel[3];
 }
 return out;
}
/** Integer hash to [0,1): the same block and seed always dissolve at the same moment. */
function blockOrder(x:number,y:number,seed:number){
 let h=(Math.imul(x,0x27d4eb2d)^Math.imul(y,0x165667b1)^Math.imul(seed+1,0x9e3779b1))|0;
 h=Math.imul(h^(h>>>15),0x85ebca6b);h=Math.imul(h^(h>>>13),0xc2b2ae35);
 return ((h^(h>>>16))>>>0)/4294967296;
}
function blockDissolve({source,scale,origin}:Frame,v:Values):Pixels{
 if(v.progress<=0)return source;
 const cell=Math.max(1,v.cell*scale),out=blank(source);
 for(let y=0,at=0;y<source.height;y++){
  const row=Math.floor((y+0.5-origin.y)/cell);
  for(let x=0;x<source.width;x++,at+=4){
   if(blockOrder(Math.floor((x+0.5-origin.x)/cell),row,v.seed)<v.progress)continue;
   for(let c=0;c<4;c++)out.data[at+c]=source.data[at+c];
  }
 }
 return out;
}

/** Exact Euclidean distance from every covered pixel to the shape's edge. */
function insideDistance(source:Pixels):Float32Array{
 const {width,height,data}=source,far=1e12,grid=new Float64Array(width*height);
 for(let i=0;i<grid.length;i++)grid[i]=data[i*4+3]>=128?far:0;
 const size=Math.max(width,height),line=new Float64Array(size),hull=new Int32Array(size),bounds=new Float64Array(size+1);
 const pass=(start:number,step:number,count:number)=>{
  for(let i=0;i<count;i++)line[i]=grid[start+i*step];
  let k=0;hull[0]=0;bounds[0]=-Infinity;bounds[1]=Infinity;
  for(let q=1;q<count;q++){
   let edge=(line[q]+q*q-line[hull[k]]-hull[k]*hull[k])/(2*q-2*hull[k]);
   while(edge<=bounds[k]){k--;edge=(line[q]+q*q-line[hull[k]]-hull[k]*hull[k])/(2*q-2*hull[k]);}
   k++;hull[k]=q;bounds[k]=edge;bounds[k+1]=Infinity;
  }
  k=0;
  for(let q=0;q<count;q++){while(bounds[k+1]<q)k++;const gap=q-hull[k];grid[start+q*step]=gap*gap+line[hull[k]];}
 };
 for(let x=0;x<width;x++)pass(x,width,height);
 for(let y=0;y<height;y++)pass(y*width,1,width);
 const out=new Float32Array(grid.length);
 for(let i=0;i<grid.length;i++)out[i]=Math.sqrt(Math.min(grid[i],far));
 return out;
}
/** One box pass over interleaved channels, clamping at the borders. */
function boxPass(from:Float32Array,to:Float32Array,width:number,height:number,channels:number,radius:number,vertical:boolean){
 const lines=vertical?width:height,count=vertical?height:width,step=(vertical?width:1)*channels,jump=(vertical?1:width)*channels,span=2*radius+1;
 for(let l=0;l<lines;l++)for(let c=0;c<channels;c++){
  const start=l*jump+c,read=(i:number)=>from[start+(i<0?0:i>=count?count-1:i)*step];
  let sum=0;for(let i=-radius;i<=radius;i++)sum+=read(i);
  for(let i=0;i<count;i++){to[start+i*step]=sum/span;sum+=read(i+radius+1)-read(i-radius);}
 }
}
function blur(values:Float32Array,width:number,height:number,channels:number,radius:number,passes:number):Float32Array{
 if(radius<1)return values;
 let from=values,to:Float32Array=new Float32Array(values.length);
 for(let i=0;i<passes*2;i++){boxPass(from,to,width,height,channels,radius,i%2===1);[from,to]=[to,from];}
 return from;
}
function frosted(pixels:Pixels,radius:number):Pixels{
 if(radius<1)return pixels;
 const {width,height,data}=pixels,values=new Float32Array(data.length),out=blank(pixels);
 for(let i=0;i<data.length;i+=4){const alpha=data[i+3]/255;values[i]=data[i]*alpha;values[i+1]=data[i+1]*alpha;values[i+2]=data[i+2]*alpha;values[i+3]=data[i+3];}
 const soft=blur(values,width,height,4,radius,3);
 for(let i=0;i<data.length;i+=4){const alpha=soft[i+3]/255;if(alpha<=0)continue;out.data[i]=soft[i]/alpha;out.data[i+1]=soft[i+1]/alpha;out.data[i+2]=soft[i+2]/alpha;out.data[i+3]=soft[i+3];}
 return out;
}
/** A convex slab with the source's silhouette: it bends what is behind it at the bezel. */
function liquidGlass({source,scale,backdrop}:Frame,v:Values):Pixels{
 const {width,height}=source,bend=v.refraction*scale,bezel=Math.max(1,v.bezel*scale),radius=Math.round(v.frost*scale/2);
 const behind=backdrop(Math.ceil(bend*(1+v.dispersion))+radius*3+2),view=frosted(behind.pixels,radius);
 // Smoothing removes the stair steps that a pixel silhouette leaves in the normals.
 const depth=blur(insideDistance(source),width,height,1,Math.min(4,Math.max(1,Math.round(bezel/12))),2);
 const out=blank(source),channel=new Float64Array(4),color=new Float64Array(3);
 for(let y=0,at=0;y<height;y++)for(let x=0;x<width;x++,at+=4){
  const alpha=source.data[at+3];if(alpha===0)continue;
  const i=y*width+x,edge=Math.min(1,Math.max(0,1-depth[i]/bezel));
  let nx=depth[y*width+Math.min(width-1,x+1)]-depth[y*width+Math.max(0,x-1)];
  let ny=depth[Math.min(height-1,y+1)*width+x]-depth[Math.max(0,y-1)*width+x];
  const slope=Math.sqrt(nx*nx+ny*ny);if(slope>1e-6){nx/=slope;ny/=slope;}else{nx=0;ny=0;}
  // Circular bevel profile: flat in the middle and steep at the rim.
  const push=bend*(1-Math.sqrt(1-edge*edge));
  // Light arrives from the upper left and leaves a weaker glint on the far rim.
  const facing=-(nx+ny)*Math.SQRT1_2,glint=v.highlight*edge*edge*edge*(facing<0?-facing:facing*0.5);
  // Lens, tint and glint are layers, so premultiplied colour keeps a transparent
  // backdrop from darkening the glass.
  let cover=0;
  for(let c=0;c<3;c++){
   const reach=push*(1+(c-1)*v.dispersion);
   sample(view,x-behind.x+nx*reach,y-behind.y+ny*reach,true,channel);
   const tinted=channel[c]*channel[3]/255*(1-v.tint)+source.data[at+c]*v.tint;
   color[c]=tinted*(1-glint)+255*glint;
   if(c===1)cover=channel[3]/255;
  }
  const visible=1-(1-cover)*(1-v.tint)*(1-glint);if(visible<=0)continue;
  for(let c=0;c<3;c++)out.data[at+c]=color[c]/visible;
  out.data[at+3]=alpha*visible;
 }
 return out;
}
const kernels:Record<PixelEffectKind,(frame:Frame,values:Values)=>Pixels>={
 liquid_glass:liquidGlass,rgb_split:rgbSplit,pixelate,wave,block_dissolve:blockDissolve,
};
/** How far, in authored pixels, an effect can paint outside its source. */
function spill(kind:PixelEffectKind,v:Values){
 switch(kind){
  case 'rgb_split':return v.offset+1;
  case 'pixelate':return v.cell;
  case 'wave':return v.amplitude+1;
  default:return 0;
 }
}

function runEffects(node:Node,context:CanvasRenderingContext2D,canvas:HTMLCanvasElement,x:number,y:number,effects:Installed[]):HTMLCanvasElement{
 const reader=canvas.getContext('2d');check(reader,'pixel effect source unavailable');
 const world=node.localToWorld(),scale=Math.sqrt(Math.abs(world.a*world.d-world.b*world.c));
 if(!(scale>1e-6))return canvas;
 const {width,height}=canvas,image=reader.getImageData(0,0,width,height,{colorSpace:'srgb'});
 // Everything painted before this node is already on the target canvas. A cached
 // ancestor has its own target whose pixels are offset from world space.
 const offset=context.getTransform().multiply(node.worldToLocal());
 const left=Math.round(x+offset.e),top=Math.round(y+offset.f);
 const backdrop=(margin:number)=>{
  const x0=Math.max(0,left-margin),y0=Math.max(0,top-margin);
  const x1=Math.min(context.canvas.width,left+width+margin),y1=Math.min(context.canvas.height,top+height+margin);
  if(x1<=x0||y1<=y0)return {pixels:{width:1,height:1,data:new Uint8ClampedArray(4)},x:0,y:0};
  const read=context.getImageData(x0,y0,x1-x0,y1-y0,{colorSpace:'srgb'});
  return {pixels:{width:read.width,height:read.height,data:read.data},x:x0-left,y:y0-top};
 };
 let pixels:Pixels={width,height,data:image.data};
 for(const effect of effects){
  const values:Values={};for(const name in effect.values)values[name]=effect.values[name]();
  pixels=kernels[effect.kind]({source:pixels,scale,origin:{x:world.e-x,y:world.f-y},backdrop},values);
 }
 const result=document.createElement('canvas');result.width=width;result.height=height;
 const writer=result.getContext('2d');check(writer,'pixel effect output unavailable');
 image.data.set(pixels.data);writer.putImageData(image,0,0);
 return result;
}

/** How far past the frame, in authored pixels, an effect needs its source to be drawn. */
function reach(kind:PixelEffectKind,v:Values){return kind==='liquid_glass'?v.bezel:spill(kind,v);}
/** Bounds the extra buffer that a zoomed effect can request, in canvas pixels per side. */
const MAX_OVERSCAN=1024;

type Hooks={requiresCache:()=>boolean;worldSpaceCacheBBox:()=>BBox;renderFromSource:(context:CanvasRenderingContext2D,source:HTMLCanvasElement,x:number,y:number)=>void};
/** Attach a validated effect stack to one node; the first entry runs first. */
export function installPixelEffects(node:Node,effects:readonly PixelEffect[]){
 check(effects.length>0&&effects.length<=4&&!installations.has(node),'invalid pixel effect stack');
 const stack=new Map<string,Installed>();
 for(const effect of effects){
  const bounds:Readonly<Record<string,Bounds>>|undefined=Object.prototype.hasOwnProperty.call(EFFECTS,effect.kind)?EFFECTS[effect.kind]:undefined;
  check(bounds&&!stack.has(effect.id),'unknown or duplicate pixel effect');
  const given=effect.parameters??{},signals:Record<string,{():number;(value:number):unknown}>={};
  for(const name of Object.keys(given))check(Object.prototype.hasOwnProperty.call(bounds,name),'unknown pixel effect parameter');
  for(const [name,[min,max,initial]] of Object.entries(bounds))signals[name]=createSignal(bounded(given[name]??initial,min,max,'pixel effect parameter'));
  stack.set(effect.id,{kind:effect.kind,bounds,values:signals,set:(name,value)=>{signals[name](value);}});
 }
 installations.set(node,stack);
 const installed=[...stack.values()];
 const total=(measure:(kind:PixelEffectKind,values:Values)=>number)=>installed.reduce((sum,effect)=>{
  const values:Values={};for(const name in effect.values)values[name]=effect.values[name]();
  return sum+measure(effect.kind,values);
 },0);
 const padding=node.cachePadding();
 node.cachePadding(()=>padding.addScalar(total(spill)));
 // These methods are part of the pinned 3.17.2 Node render path.
 const hooks=node as unknown as Hooks,draw=hooks.renderFromSource;
 check(typeof draw==='function'&&typeof hooks.requiresCache==='function'&&typeof hooks.worldSpaceCacheBBox==='function','native cached render path changed');
 hooks.requiresCache=()=>true;
 // The native box is cut at the frame, which would leave effects sampling empty pixels
 // when the node continues past it. This is the same box with room for the effects.
 hooks.worldSpaceCacheBBox=()=>{
  const view=node.view(),world=node.localToWorld(),scale=Math.sqrt(Math.abs(world.a*world.d-world.b*world.c));
  const frame=BBox.fromPoints(...BBox.fromSizeCentered(view.size()).expand(view.cachePadding()).transformCorners(view.localToWorld()));
  const own=BBox.fromPoints(...node.cacheBBox().transformCorners(world));
  return frame.expand(Math.min(MAX_OVERSCAN,Math.ceil(total(reach)*scale))).intersection(own).pixelPerfect.expand(2);
 };
 hooks.renderFromSource=(context,source,x,y)=>draw.call(node,context,runEffects(node,context,source,x,y,installed),x,y);
}
/** Current value and bounded setter of one parameter. Overshooting curves clamp. */
export function pixelEffectParameter(node:Node,effect:string,parameter:string){
 const entry=installations.get(node)?.get(effect);
 check(entry&&Object.prototype.hasOwnProperty.call(entry.bounds,parameter),'unknown pixel effect parameter');
 const [min,max]=entry.bounds[parameter];
 return {get:entry.values[parameter],set:(value:number)=>entry.set(parameter,Math.min(max,Math.max(min,value)))};
}
