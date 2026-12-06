declare function SwaggerUIBundle(config: {
  url: string
  dom_id: string
  layout: string
  deepLinking: boolean
  validatorUrl: null
}): void

SwaggerUIBundle({
  url: '/api/openapi.json',
  dom_id: '#swagger',
  layout: 'BaseLayout',
  deepLinking: true,
  validatorUrl: null,
})
