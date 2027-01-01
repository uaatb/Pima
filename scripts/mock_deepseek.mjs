#!/usr/bin/env node
// Tiny local OpenAI-compatible mock for exercising the desktop app end to end.
// It is NOT used in normal operation; the app talks to the real DeepSeek API.
//
//   node scripts/mock_deepseek.mjs [port]
//
// Scripted behaviour:
//   - messages containing “改成”/“改价” → one watch_quote.set_price call
//   - messages containing “查” → one watch_quote.find call
//   - messages containing “新增” → one watch_quote.add_item call
//   - messages asking to quote (or a short work-list line) → one watch_quote.quote call
//   - anything else → a plain mock reply
// After a tool result comes back, it returns a final assistant text.

import http from 'node:http'
import fs from 'node:fs'
import path from 'node:path'
import process from 'node:process'

const port = Number(process.argv[2] || 8765)
const logFile = process.env.MOCK_DEEPSEEK_LOG || ''
let requestCount = 0

function log(entry) {
  const line = JSON.stringify(entry)
  if (logFile) fs.appendFileSync(logFile, line + '\n', 'utf8')
  console.log(line)
}

function completion(message, finishReason, reasoning = null, model = 'deepseek-flash') {
  return {
    id: 'chatcmpl-mock-' + Date.now(),
    object: 'chat.completion',
    created: Math.floor(Date.now() / 1000),
    model,
    choices: [{ index: 0, message, finish_reason: finishReason }],
    usage: {
      prompt_tokens: 1200,
      completion_tokens: 280,
      total_tokens: 1480,
      prompt_cache_hit_tokens: 900,
      prompt_cache_miss_tokens: 300,
      completion_tokens_details: { reasoning_tokens: reasoning ? 120 : 0 },
    },
  }
}

function toolCall(action, args, id = 'call_mock_' + Date.now()) {
  return {
    id,
    type: 'function',
    function: { name: 'watch_quote', arguments: JSON.stringify({ action, ...args }) },
  }
}

function describeToolResult(messages, toolCallArgs) {
  const tool = [...messages].reverse().find((m) => m.role === 'tool')
  const content = String(tool?.content ?? '').trim()
  if (toolCallArgs.action === 'quote') return content || '报价完成。'
  if (toolCallArgs.action === 'find') return '已查到，报价如下：\n\n' + content
  return content + '\n\n右侧价目库已同步更新，还需要我帮你报价吗？'
}

const server = http.createServer((req, res) => {
  if (req.method === 'GET' && req.url.endsWith('/models')) {
    const payload = JSON.stringify({
      object: 'list',
      data: [
        {
          id: 'deepseek-flash',
          object: 'model',
          owned_by: 'deepseek',
          name: 'DeepSeek-V4.1-Flash',
          context_window: 1048576,
          max_output_tokens: 393216,
          input_modalities: ['text', 'image'],
          output_modalities: ['text'],
          effort: { supported_levels: ['low', 'high', 'max'], default_level: 'high' },
        },
        {
          id: 'deepseek-v4-pro',
          object: 'model',
          owned_by: 'deepseek',
          name: 'DeepSeek-V4-Pro',
          context_window: 1048576,
          max_output_tokens: 393216,
          input_modalities: ['text'],
          output_modalities: ['text'],
          effort: { supported_levels: ['low', 'high', 'max'], default_level: 'high' },
        },
      ],
    })
    res.writeHead(200, { 'Content-Type': 'application/json', 'Content-Length': Buffer.byteLength(payload) })
    res.end(payload)
    return
  }
  if (req.method !== 'POST' || !req.url.endsWith('/chat/completions')) {
    res.writeHead(404, { 'Content-Type': 'application/json' })
    res.end(JSON.stringify({ error: { message: 'Not found' } }))
    return
  }
  let raw = ''
  req.setEncoding('utf8')
  req.on('data', (chunk) => (raw += chunk))
  req.on('end', () => {
    requestCount += 1
    let body
    try {
      body = JSON.parse(raw)
    } catch (error) {
      res.writeHead(400, { 'Content-Type': 'application/json' })
      res.end(JSON.stringify({ error: { message: 'Bad JSON: ' + error.message } }))
      return
    }
    const messages = Array.isArray(body.messages) ? body.messages : []
    const last = messages[messages.length - 1] || {}
    const effort = typeof body.reasoning_effort === 'string' ? body.reasoning_effort : null
    const model = typeof body.model === 'string' ? body.model : 'deepseek-flash'
    const thinking = effort !== 'none'
    const reasoning = thinking ? '先核对价目库，再给出结论。' : null
    log({
      n: requestCount,
      method: req.method,
      url: req.url,
      auth: req.headers.authorization ? req.headers.authorization.replace(/sk-[^\s]+/, 'sk-***') : null,
      model,
      reasoningEffort: effort,
      hasTools: Array.isArray(body.tools) && body.tools.length > 0,
      lastRole: last.role,
      lastContent: typeof last.content === 'string' ? last.content.slice(0, 120) : last.content,
    })

    let reply
    if (last.role === 'tool') {
      // Find the most recent assistant tool call to know which action ran.
      let args = {}
      for (let i = messages.length - 2; i >= 0; i -= 1) {
        const calls = messages[i].tool_calls
        if (Array.isArray(calls) && calls.length > 0) {
          try { args = JSON.parse(calls[0].function.arguments) } catch { args = {} }
          break
        }
      }
      reply = completion({ role: 'assistant', content: describeToolResult(messages, args) }, 'stop', reasoning, model)
    } else {
      const text = typeof last.content === 'string' ? last.content.trim() : ''
      if (text.includes('改成') || text.includes('改价')) {
        const priceMatch = text.match(/(\d+(?:\.\d+)?)\s*(?:元|块|块钱)?\s*$/u)
        const price = priceMatch ? Number(priceMatch[1]) : 80
        let query = 'gt6/46 自带中框组件'
        if (text.includes('更换外屏') || text.includes('换外屏')) query = 'gt6/46 更换外屏'
        if (text.includes('中框')) query = 'gt6/46 自带中框组件'
        reply = completion({
          role: 'assistant',
          content: null,
          tool_calls: [toolCall('set_price', { query, price })],
        }, 'tool_calls', reasoning, model)
      } else if (text.includes('查')) {
        const modelMatch = text.match(/(gt\s*\d+(?:pro|Pro|PRO)?(?:\/\d+)?)/i)
        reply = completion({
          role: 'assistant',
          content: null,
          tool_calls: [toolCall('find', { query: modelMatch ? modelMatch[1].replace(/\s+/g, '') : 'GT6/46' })],
        }, 'tool_calls', reasoning, model)
      } else if (text.includes('新增')) {
        reply = completion({
          role: 'assistant',
          content: null,
          tool_calls: [toolCall('add_item', {
            model: 'GT6/46', item: '更换电池', color: '黑色', price: 55, remark: '本地 mock 新增',
          })],
        }, 'tool_calls', reasoning, model)
      } else if (text.includes('报价') || /^(gt|watch|fit|非凡)/i.test(text) || text.includes('\n')) {
        const args = {}
        if (!/^(按当前清单|按预设报价|按当前清单报价)[。.!！]?$/.test(text)) args.text = text
        reply = completion({
          role: 'assistant',
          content: null,
          tool_calls: [toolCall('quote', args)],
        }, 'tool_calls', reasoning, model)
      } else {
        reply = completion({
          role: 'assistant',
          content: '这是本地 Mock DeepSeek 的回复：已收到「' + text.slice(0, 30) + '」。你可以在右下角设置里填入真实 API Key 切换到真实模型。',
        }, 'stop', reasoning, model)
      }
    }
    if (thinking) {
      reply.choices[0].message.reasoning_content = '先核对价目库，再给出结论。'
    }
    const payload = JSON.stringify(reply)
    res.writeHead(200, { 'Content-Type': 'application/json', 'Content-Length': Buffer.byteLength(payload) })
    res.end(payload)
  })
})

server.listen(port, '127.0.0.1', () => {
  console.log(`mock DeepSeek listening on http://127.0.0.1:${port}`)
})
