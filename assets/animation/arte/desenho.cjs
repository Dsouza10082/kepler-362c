const {Path2D} = require("@napi-rs/canvas");
function draw(c,row,i){
 const ctx=c.getContext('2d'), {sin,cos,PI,max,min}=Math,T=2*PI,t=T*i/16,
 O='#ff7809',C='#2ce9fa',P='#ff66ca',Y='#ffcc31',R='#ff394b',G='#37eca2',W='#edf3ff',K='#090a11',metal='#d3d9e8';
 let color=[O,C,O,P,Y,R,G][row];
 ctx.resetTransform();ctx.clearRect(0,0,c.width,c.height);ctx.scale(c.width/1350,c.height/1350);ctx.translate(48,64);ctx.lineJoin='round';ctx.lineCap='round';
 const push=(x=0,y=0,a=0,w=1,h=w)=>{ctx.save();ctx.translate(x,y);ctx.rotate(a);ctx.scale(w,h)},pop=()=>ctx.restore();
 function path(d,f,s,n=1){let p=typeof d=='string'?new Path2D(d):d;if(f){ctx.fillStyle=f;ctx.fill(p)}if(s){ctx.lineWidth=n;ctx.strokeStyle=s;ctx.stroke(p)}return p}
 function grad(x,y,u,v,...colors){let g=ctx.createLinearGradient(x,y,u,v);colors.forEach((v,i)=>g.addColorStop(i/(colors.length-1),v));return g}
 function disc(x,y,r,f,s,n){let p=new Path2D();p.arc(x,y,r,0,T);return path(p,f,s,n)}
 function rect(x,y,w,h,r,f,s,n){let p=new Path2D();p.roundRect(x,y,w,h,r);return path(p,f,s,n)}
 const line=(d,s,n)=>path(d,null,s,n);
 const ease=x=>0.5-0.5*cos(PI*min(1,max(0,x))),s=sin(t),q=cos(t),pulse=(1-cos(t*2))/2;
 const [idle,scan,run,bug,warn,attack,done]=[0,1,2,3,4,5,6].map(k=>k===row);
 const jump=done?[0,20,28,-5,-34,-48,-53,-48,-34,-5,32,14,-4,0,0,0][i]:0;
 let rise=done?ease((i-1)/4)*(1-ease((i-8)/5)):0;
 let bob=idle?14*s:scan?8*q:run?13*cos(t*4):bug?-16*pulse:warn?-22*pulse:attack?10*cos(2*t):0;
 let tilt=idle?.017*s:scan?.072*s:run?.035*sin(2*t):bug?-.084+.04*s:warn?.086*s:attack?.036*sin(t*2):-.066*rise;
 let lean=scan?33*s:run?14*sin(t*2):bug?-20:warn?22*s:attack?10*sin(2*t):0;
 push(0,Math.min(jump,0));
 // articulated tail
 const tx=1040+36*sin(t+.5),ty=782+(run?54:39)*cos(t+.3)-22*rise;
 const tail='M758 1076 C924 1069 984 976 '+(tx-31)+' '+(ty+117)+' Q'+(tx-30)+' '+(ty+52)+' '+tx+' '+ty;
 line(tail,metal,66);line(tail,'#101017',48);
 push(tx,ty,.21*sin(t+.3)-.14*rise);
 path('M-80 -12 Q-24 -76 86 -120 L71 48 Q18 -23 -80 -12Z',grad(0,-95,52,10,'#ff9120','#ff5100'),W,10);
 pop();
 // segmented lower body
 let bend=bob*.54+max(0,jump);
 push(625,1200,0,1,1-bend/310);ctx.translate(-625,-1200);
 path('M448 922 Q416 1000 421 1128 Q386 1150 394 1197 Q398 1204 509 1200 Q527 1200 529 1184 Q538 1118 560 1084 L690 1084 Q713 1120 722 1184 Q725 1203 747 1200 L850 1200 Q879 1171 831 1126 L805 960Z',grad(414,1030,835,1060,'#262633','#060609','#09090e','#272734'),metal,12);
 for(let a of [-1,1]){push(625,0,0,a,1);path('M119 1155 Q165 1102 207 1154Z',grad(113,0,209,0,'#31313d','#58596b'));pop()}pop();
 push(0,bend);
 path('M498 712 Q402 815 443 998 C518 1064 734 1064 808 998 Q850 822 754 711Z',grad(430,899,812,900,'#393948','#1b1b25','#292935','#111118'),'#08090e',8);
 path('M450 994 Q452 863 528 770 Q470 928 491 1021Z','#414151');
 // articulated arms pivot at shoulders
 for(let a of [-1,1]){
 let arm=idle?.05*s:scan?.1+.075*s*a:run?.26+.18*sin(t*4)*a:bug?.18-.18*a+.08*s:warn?.36+.26*pulse:attack?.22+.12*pulse:rise*.98+.08;
 push(625,0,0,a,1);push(130,770,-arm);ctx.translate(-130,-770);
 path('M94 725 C172 752 288 893 255 995 Q208 1084 175 994 Q171 890 94 775Z',grad(149,831,251,1008,'#12121b','#292932','#08090e'),metal,11);
 path('M177 939 Q211 906 260 919 L262 950 Q220 934 181 968Z',grad(180,920,260,947,'#505264','#86889a','#515363'));
 pop();pop()}
 pop();
 // head
 push(624+lean,450+bob+max(0,jump),tilt);ctx.translate(-624,-450);
 path('M223 390 C253 235 451 134 623 136 C796 132 994 230 1018 404 C1065 717 865 767 624 767 C375 767 165 710 223 390Z',grad(445,127,755,770,'#1c1c26','#34343f','#23232d','#171721'),metal,12);
 path('M367 274 Q463 109 743 170 Q535 191 367 274Z',grad(350,150,738,213,'#686979','#494957'));
 for(let a of [-1,1]){
 push(625,0,0,a,1);
 path('M-267 241 Q-270 329 -378 358 Q-411 364 -442 289 Q-478 196 -422 61 Q-396 167 -286 220 Q-268 226 -267 241Z',grad(-439,273,-326,146,'#08080c','#1d1d25','#06060a'),metal,11);
 path('M-421 89 Q-404 192 -291 238 Q-296 266 -320 292 Q-427 259 -421 89Z',grad(-406,128,-333,280,'#606071','#292a35'));
 pop()}
 path('M270 514 C263 414 307 360 391 366 Q626 393 848 366 C964 354 992 435 968 558 C942 695 831 717 618 717 C403 717 282 688 270 514Z',grad(460,360,600,737,'#060608','#0b0b10','#424350'));
 const glass=path('M298 515 C293 429 329 382 387 383 Q624 409 854 380 C944 374 973 458 951 552 C923 681 820 701 620 701 C416 701 311 673 298 515Z',grad(490,373,697,713,'#101017','#040407','#09090c'));
 path('M306 507 Q301 378 403 391 L632 407 Q403 422 306 507Z',grad(335,385,533,467,'#60606c','#13131b'));
 let blink=idle?[1,1,1,1,1,1,1,1,1,1,.74,.075,.94,1,1,1][i]:1;
 let eyeX=scan?52*s:run?20*sin(2*t):bug?-30:warn?35*s:0;
 for(let a of [-1,1]){
 push(623+eyeX,571+(scan?25*q:run?18:bug?16:0),0,a,1);
 push(157,0,attack?-.18:warn?.16:0,1,blink*(warn?1.25:1));
 ctx.shadowColor=color;ctx.shadowBlur=27*c.width/1350;
 if(done&&i>2)line('M-63 13 Q0 -68 63 13',G,34);
 else path('M-80 43 Q-95 49 -88 39 Q-9 -20 36 -42 C73 -62 93 -2 65 14 Q11 36 -80 43Z',grad(0,-35,0,44,color,run?'#ffbf35':color));
 pop();pop()}
 if(scan){
  ctx.save();ctx.clip(glass);let x=626+279*s;
  ctx.fillStyle=grad(x-71,0,x+71,0,'#21e8ff00','#21e8ff70','#21e8ff00');ctx.fillRect(x-71,365,142,370);
  line('M'+x+' 380 v330',C,12);ctx.restore();
  for(let a of [-1,1])for(let b of [-1,1]){push(625,539,0,a,b);line('M210 114 H269 V59',C,12);pop()}
 }
 pop();
 push(625,903+bend);
 if(idle||scan){
 path('M-85 -62 Q-83 -66 -77 -63 L4 -21 Q9 -18 9 -9 L9 1 Q9 7 1 11 L-75 50 Q-84 54 -84 46 L-84 26 L-28 -5 L-85 -34Z',O);
 rect(0,24,83,26,6,O);
 }
 if(run){for(let j=0;j<3;j++){push((j-1)*90,0);ctx.globalAlpha=.38+.62*(1+cos(2*t-j*T/3))/2;line('M-23 -50 L28 0 L-23 50',O,32);pop()}}
 if(bug){
 push(0,6-15*pulse,.12*s,.96+.08*pulse);
 disc(0,0,153,K,metal,10);
 for(let a of [-1,1]){push(0,0,0,a,1);line('M19 -60 L50 -96 M40 -26 L84 -49 M44 10 H96 M47 44 L81 70',P,17);pop()}
 disc(0,-44,39,P);rect(-57,-30,114,112,54,P);line('M-55 -27 H55 M0 -22 V85',K,11);
 pop()}
 if(warn){
 push(0,0,0,.92+.12*pulse);
 path('M-26 -129 Q0 -175 26 -129 L161 89 Q185 130 134 130 H-134 Q-185 130 -161 89 Z',Y,K,15);
 rect(-17,-65,34,101,15,K);disc(0,76,19,K);pop()}
 if(attack){
 push(0,0,0,1-.065*pulse);
 path('M0 -166 Q78 -121 151 -116 C151 15 145 95 0 174 C-145 95 -151 15 -151 -116 Q-77 -121 0 -166Z',R,W,10);
 line('M-40 0 V-36 C-40 -95 40 -95 40 -36 V0',K,24);rect(-66,-10,132,88,16,K);disc(0,26,14,W);line('M0 26 V48',W,11);pop()}
 if(done){
 let scale=.72+.3*ease(i/4)+.07*sin(t*2)*(1-ease((i-8)/7));
 push(0,0,0,scale);
 disc(0,0,137,G,W,11);
 ctx.setLineDash([260*ease((i+2)/6),800]);line('M-73 0 L-18 51 L78 -56',K,36);ctx.setLineDash([]);pop()}
 pop();
 for(let a of [-1,1]){
 push(625,0,0,a,1);
 if(warn){
 push(494,420,.09*s,.81+.19*pulse);line('M0 -88 Q62 0 0 88',Y,26);line('M60 -144 Q156 0 60 144',Y,26);pop()}
 if(attack){
 for(let j=0;j<2;j++){push(552-j*70-32*pulse,480);line('M41 -74 L-20 0 L41 74',R,33);pop()}}
 if(run&&a<0){push(462,806+40*sin(4*t)*a);line('M-31 0 h'+(94+32*a*cos(4*t)),O,21);line('M-53 53 h68',O,18);pop()}
 if(bug||done){
 let u=done?rise:.7+.27*cos(2*t+1.6*a);
 if(u>.02){push(494+61*u,545-85*u+44*a,.1*t,.91*u);path('M0 -77 Q8 -7 68 0 Q7 9 0 77 Q-9 7 -68 0 Q-8 -7 0 -77Z',color);pop()}}
 pop()}
 pop()
}

module.exports = draw;
