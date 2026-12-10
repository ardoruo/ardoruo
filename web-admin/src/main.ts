import './app.css';
import { mount } from 'svelte';
import App from './App.svelte';

const target = document.getElementById('app');

if (!target) {
  if (import.meta.env.DEV) {
    console.error('找不到掛載節點 #app，無法啟動管理後台。');
  }
} else {
  mount(App, { target });
}
