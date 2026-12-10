import axios from 'axios';
const root = '/api';
const api = axios.create({ baseURL: 'https://example.com/v1/' });
export async function books(id: string, unknownUrl: string) {
  await fetch('/api/books');
  await fetch(`${root}/books/${id}`, { method: 'PATCH' });
  await fetch(unknownUrl);
  await axios({ url: '/api/books', method: 'post' });
  await axios.get('/api/books');
  await axios.post('/api/books', {});
  await axios.put('/api/books', {});
  await axios.patch('/api/books', {});
  await axios.delete('/api/books');
  await axios.request({ url: '/api/books', method: 'head' });
  await api.get(`/books/${id}`);
  await api({ url: '/books', method: 'post' });
}
