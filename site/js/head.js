(d=>{d.classList.add("js");try{const t=localStorage.getItem("theme");if(t)d.dataset.theme=t;
if("{{lang}}"==="en"&&!location.hash&&!localStorage.getItem("porta-lang")){const l=(navigator.languages||[]).map(x=>x.slice(0,2)).find(x=>["en","de","es","fr","it"].includes(x));if(l&&l!=="en")location.replace(l+"/")}}catch(e){}})(document.documentElement)
