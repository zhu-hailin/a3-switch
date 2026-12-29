import assert from "node:assert/strict";
import {randomUUID} from "node:crypto";
const { A3_TEST_ADDR: addr, A3_TEST_KEY: key } = process.env;
assert(/^127\.0\.0\.1:\d+$/.test(addr) && key);
const model="deepseek-v4.1-flash-1214（Trae）";
async function ask(session, messages, tools, target=addr) {
  assert(/^127\.0\.0\.1:\d+$/.test(target));
  const res=await fetch("http://"+target+"/v1/messages",{
    method:"POST", headers:{"x-api-key":key,"content-type":"application/json","x-session-id":session},
    body:JSON.stringify({model, messages, tools, max_tokens:512, reasoning_effort:"low"}),
    redirect:"error",signal:AbortSignal.timeout(90000),
  });
  const x=await res.json();
  assert(res.ok, "HTTP "+res.status+" "+x.error?.message?.slice(0,120));
  const text=x.content.filter(p=>p.type==="text").map(p=>p.text).join("");
  console.log("SUMMARY",target===addr?"primary":"full",messages.length,x.stop_reason, x.usage.input_tokens,x.usage.cache_read_input_tokens,x.usage.credit);
  return {text,call:x.content.find(p=>p.type==="tool_use")};
}
async function tool() {
  const session=randomUUID();
  const tools=[{name:"lookup",description:"Get the receipt code",input_schema:{type:"object",properties:{item:{type:"string"}},required:["item"]}}];
  const m=[{role:"user",content:"Call lookup once with item book. After receiving the result reply only with its receipt code."}];
  const {call,text}=await ask(session,m,tools);
  assert(call?.name==="lookup" && call.input.item==="book");
  const code=randomUUID().slice(0,8);
  m.push({role:"assistant",content:[...(text?[{type:"text",text}]:[]),call]},{role:"user",content:[{type:"tool_result",tool_use_id:call.id,content:"Receipt code: "+code}]});
  const reply=await ask(session,m,tools);
  assert(reply.text.includes(code),"tool result was not recalled");
}
async function compare() {
  const cold=process.env.A3_COLD_ADDRS.split(",");
  const session=randomUUID(), code=randomUUID().slice(0,8);
  const m=[{role:"user",content:"Text exercise. The product serial is "+code+". Here is the filler: "+"neutral sample word ".repeat(500)+". What is 2+2? Answer only 4. Do not use tools."}];
  let reply=await ask(session,m);
  assert.equal(reply.text.trim(),"4");
  for (let i=0;i<2;i++) {
    m.push({role:"assistant",content:reply.text},{role:"user",content:(i?"Repeat":"Give")+" the original product serial only. Do not use tools."});
    for (const target of i?[cold[i],addr]:[addr,cold[i]]) {
      const result=await ask(session,m,undefined,target);
      assert(result.text.includes(code),"original serial was not recalled");
      if(target===addr) reply=result;
    }
  }
}
await compare();
await tool();
