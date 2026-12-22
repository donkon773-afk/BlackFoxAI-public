"use strict";
// Собственный стиль схемы OpenMapTiles, без внешних ресурсов и спрайтов.
// Подписи источника обязательны по лицензиям; 2025 — только некоммерческое использование.
const blackfoxSatAttribution = year => "Снимки: <a href='https://cloudless.eox.at' target='_blank' rel='noopener'>EOxCloudless</a>, EOX IT Services GmbH (Contains modified Copernicus Sentinel data "+year+"), "+(year==="2017"?"CC BY 4.0":"CC BY-NC-SA 4.0");
// view: "map" — схема; "sat" — только снимки; "hybrid" — снимки с дорогами, границами и названиями.
function blackfoxMapStyle(region = "ukraine", dark = false, view = "map", year = "2025") {
  const c = dark ? {land:"#202a31",water:"#173b51",park:"#263e34",forest:"#294738",road:"#919da3",major:"#d8b775",text:"#e2e9ec",halo:"#202a31",building:"#43515b"}
    : {land:"#f3f0e7",water:"#b1d9e8",park:"#dce9c8",forest:"#b9d5b2",road:"#fffdf6",major:"#edb874",text:"#2b3c43",halo:"#fffdf6",building:"#d6cdc1"};
  const layers = [{id:"land",type:"background",paint:{"background-color":c.land}}];
  const add = (id,type,sourceLayer,paint,extra={}) => layers.push({id,type,source:"osm","source-layer":sourceLayer,paint,...extra});
  add("landuse","fill","landuse",{"fill-color":c.park,"fill-opacity":.7});
  add("wood","fill","landcover",{"fill-color":c.forest,"fill-opacity":.8},{filter:["in",["get","class"],["literal",["wood","grass","farmland"]]]});
  add("water","fill","water",{"fill-color":c.water});
  add("waterway","line","waterway",{"line-color":c.water,"line-width":["interpolate",["linear"],["zoom"],8,.5,16,3]});
  add("buildings","fill","building",{"fill-color":c.building,"fill-outline-color":dark?"#53616a":"#c4b9aa"},{minzoom:14});
  add("borders","line","boundary",{"line-color":dark?"#9c8bad":"#9a779e","line-width":["interpolate",["linear"],["zoom"],4,.6,12,2],"line-dasharray":[4,2]});
  for (const [id,classes,color,width,min] of [
    ["paths",["path","track"],dark?"#8a9683":"#a6a78d",2,12],
    ["local",["minor","service"],c.road,5,11],
    ["secondary",["secondary","tertiary"],c.road,7,7],
    ["primary",["primary","trunk"],c.major,9,5],
    ["motorway",["motorway"],c.major,11,4]]) {
    add(id,"line","transportation",{"line-color":color,"line-width":["interpolate",["linear"],["zoom"],min,.7,16,width]},
      {minzoom:min,filter:["in",["get","class"],["literal",classes]],layout:{"line-cap":"round","line-join":"round"}});
  }
  add("rail","line","transportation",{"line-color":dark?"#667880":"#8e9597","line-width":1.5,"line-dasharray":[3,2]},
    {minzoom:9,filter:["==",["get","class"],"rail"]});
  const label = ["coalesce",["get","name:uk"],["get","name:ru"],["get","name"],["get","name:en"],""];
  const text = {"text-color":c.text,"text-halo-color":c.halo,"text-halo-width":1.4};
  add("street-names","symbol","transportation_name",text,{minzoom:13,layout:{"symbol-placement":"line","text-field":label,"text-font":["Noto Sans Regular"],"text-size":12}});
  add("places","symbol","place",text,{layout:{"text-field":label,"text-font":["Noto Sans Medium"],"text-size":["interpolate",["linear"],["zoom"],4,11,12,18],"text-max-width":9}});
  add("poi","symbol","poi",text,{minzoom:15,filter:["in",["get","class"],["literal",["hospital","park","railway","bus","school","university"]]],
    layout:{"text-field":label,"text-font":["Noto Sans Regular"],"text-size":11,"text-max-width":8}});
  const sources = {osm:{type:"vector",url:"pmtiles://"+location.origin+"/maps/data/"+region+".pmtiles",attribution:"© OpenMapTiles © участники OpenStreetMap"}};
  let shown = layers;
  if (view === "sat" || view === "hybrid") {
    sources.sat = {type:"raster",tiles:[location.origin+"/api/maps/sat/"+year+"/{z}/{x}/{y}.jpg"],tileSize:256,maxzoom:14,attribution:blackfoxSatAttribution(year)};
    shown = [{id:"land",type:"background",paint:{"background-color":"#1d2a33"}},{id:"satellite",type:"raster",source:"sat"}];
    if (view === "hybrid") {
      // Дороги полупрозрачные поверх снимка, подписи белые с тёмной обводкой — читаются и на полях, и на лесе.
      const keep = ["borders","paths","local","secondary","primary","motorway","rail","street-names","places","poi"];
      for (const layer of layers.filter(l => keep.includes(l.id))) {
        const paint = {...layer.paint};
        if (layer.type === "symbol") Object.assign(paint, {"text-color":"#ffffff","text-halo-color":"rgba(0,0,0,.85)","text-halo-width":1.6});
        else { paint["line-opacity"] = .75; if (layer.id === "borders") paint["line-color"] = "#f3d9ff"; }
        shown.push({...layer,paint});
      }
    }
  }
  return {version:8,glyphs:location.origin+"/maps/fonts/{fontstack}/{range}.pbf",sources,layers:shown};
}
globalThis.blackfoxMapStyle = blackfoxMapStyle;
