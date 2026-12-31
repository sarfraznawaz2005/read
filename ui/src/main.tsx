import './api'
import './extract'
import './assets/main.css'
import 'highlight.js/styles/atom-one-dark.css'

import { StrictMode } from 'react'
import { createRoot } from 'react-dom/client'
import App from './App'

createRoot(document.getElementById('root')!).render(
  <StrictMode>
    <App />
  </StrictMode>
)
