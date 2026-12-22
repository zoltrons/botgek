'use strict';
document.getElementById('login-form').addEventListener('submit', async event => {
    event.preventDefault();
    const field = document.getElementById('admin-token');
    const button = document.getElementById('login-submit');
    const status = document.getElementById('login-status');
    button.disabled = true;
    status.textContent = 'Checking…';
    try {
        const response = await fetch('/api/auth/login', {
            method: 'POST', credentials: 'same-origin',
            headers: { 'Content-Type': 'application/json', 'X-Botgek-Request': '1' },
            body: JSON.stringify({ token: field.value })
        });
        field.value = '';
        if (!response.ok) {
            status.textContent = response.status === 429 ? 'Too many attempts. Try again in a minute.' : 'Could not log in. Check the token and the server configuration.';
            return;
        }
        window.location.replace('/');
    } catch (_) {
        field.value = '';
        status.textContent = 'Could not reach the server. Check your connection.';
    } finally { button.disabled = false; }
});
