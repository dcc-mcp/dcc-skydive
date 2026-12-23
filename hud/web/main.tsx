import { createRoot } from 'react-dom/client'
import { AgentModelSelector } from './AgentModelSelector'

const root = createRoot(document.getElementById("models")!)
window.renderModels = (catalog, onChange) => {
  root.render(<AgentModelSelector
    models={catalog.models} value={catalog.model}
    onChange={onChange} disabled={catalog.disabled}
    label="执行模型" compact
  />)
}
